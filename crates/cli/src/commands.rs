//! What each subcommand does.

use std::{
    io::{self, BufRead as _, IsTerminal as _, Write as _},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, anyhow, bail};
use tokio::runtime::Runtime;
use univpn_core::{
    Failure, Secret,
    identity::{Identity, IdentityError},
    ipc::{Client, ConnectRequest, Event, Phase, Request, Status},
    profile::{Profile, ProfileStore, import_legacy},
    secrets::{SecretKind, Secrets, SecretsError},
    session::Gateway,
    tls::ServerCertificate,
    wire::AuthMethod,
};

use crate::AddArgs;

pub fn connect(
    runtime: &Runtime,
    name: Option<&str>,
    password_stdin: bool,
    save: bool,
) -> Result<()> {
    let store = ProfileStore::open_default()?;
    let mut profiles = store.load()?;
    let ix = find(&profiles, name)?;
    // Fail before asking for passwords when they'd be of no use.
    drop(service()?);
    // Opening the store can make the desktop ask to unlock it.
    let secrets = (save || profiles[ix].has_saved_passwords)
        .then(|| runtime.block_on(Secrets::open()).ok())
        .flatten();
    if save && secrets.is_none() {
        bail!("Can’t save the password: no system password store is running.");
    }
    if profiles[ix].fingerprint.is_none() {
        let certificate = match runtime.block_on(gateway(&profiles[ix]).greet()) {
            Err(Failure::UntrustedGateway { certificate }) => certificate,
            Err(failure) => return Err(failure.into()),
            Ok(_) => bail!("The gateway was accepted without a check."),
        };
        confirm_certificate(&certificate)?;
        profiles[ix].fingerprint = Some(certificate.fingerprint);
        store.save(&profiles)?;
    }
    let profile = &profiles[ix];
    let saved = |kind| {
        let secrets = secrets.as_ref()?;
        runtime.block_on(secrets.get(profile.id, kind)).ok()?
    };

    let (identity, certificate_password) = match &profile.certificate {
        None => (None, Secret::default()),
        Some(path) => {
            let first = saved(SecretKind::Certificate).unwrap_or_default();
            match Identity::load(path, &first) {
                Ok((identity, _)) => (Some(identity), first),
                Err(IdentityError::Open) => {
                    let entered = ask_password("Certificate password: ")?;
                    (Some(Identity::load(path, &entered)?.0), entered)
                }
                Err(error) => return Err(error.into()),
            }
        }
    };
    let mut password = if password_stdin {
        let mut line = zeroize::Zeroizing::new(String::new());
        io::stdin().lock().read_line(&mut line)?;
        Secret::new(line.trim_end_matches(['\r', '\n']))
    } else {
        saved(SecretKind::Account).unwrap_or_default()
    };
    let status = loop {
        let request = ConnectRequest::new(profile, password.clone(), identity.clone());
        let status = follow(request)?;
        match status.failure {
            // Only the gateway knows whether it wants a password at all.
            Some(Failure::PasswordRequired) if !password_stdin => {
                password = ask_password(&format!("Password for {}: ", profile.name))?;
                if password.is_empty() {
                    bail!("Not connected: this gateway needs a password.");
                }
            }
            Some(failure) => return Err(failure.into()),
            None if status.phase == Phase::Connected => break status,
            None => bail!("Disconnected."),
        }
    };
    // Saved only now, so that a mistyped password isn't kept.
    if save && let Some(secrets) = &secrets {
        runtime.block_on(async {
            for (kind, value) in [
                (SecretKind::Account, &password),
                (SecretKind::Certificate, &certificate_password),
            ] {
                secrets.set(profile.id, kind, &profile.name, value).await?;
            }
            Ok::<_, SecretsError>(())
        })?;
        let id = profile.id;
        let mut profiles = store.load()?;
        if let Some(profile) = profiles.iter_mut().find(|profile| profile.id == id) {
            profile.has_saved_passwords = true;
        }
        store.save(&profiles)?;
    }
    print_status(&status)
}

/// Starts a connection and waits until it is up or has failed.
fn follow(request: ConnectRequest) -> Result<Status> {
    let mut client = service()?;
    client.send(&Request::Connect(Box::new(request)))?;
    next_status(&mut client)?;
    client.send(&Request::Watch)?;
    let mut shown = Phase::Disconnected;
    loop {
        let status = next_status(&mut client)?;
        if matches!(status.phase, Phase::Connected | Phase::Disconnected) {
            return Ok(status);
        }
        if status.phase != shown {
            shown = status.phase;
            eprintln!("{}", shown.label());
        }
    }
}

pub fn disconnect() -> Result<()> {
    let mut client = service()?;
    client.send(&Request::Disconnect)?;
    let status = next_status(&mut client)?;
    println!("{}", status.phase.label());
    Ok(())
}

pub fn status(json: bool) -> Result<()> {
    let mut client = service()?;
    client.send(&Request::Watch)?;
    let status = next_status(&mut client)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&status)?);
        return Ok(());
    }
    print_status(&status)
}

fn print_status(status: &Status) -> Result<()> {
    println!("{}", status.phase.label());
    if let Some(failure) = &status.failure {
        println!("  {failure}");
    }
    let Some(connection) = status
        .connection
        .as_ref()
        .filter(|_| status.phase.is_active())
    else {
        return Ok(());
    };
    println!("  Connection  {} ({})", connection.name, connection.gateway);
    if let Some(network) = &connection.network {
        let since = UNIX_EPOCH + Duration::from_secs(network.since);
        let elapsed = SystemTime::now().duration_since(since).unwrap_or_default();
        let minutes = elapsed.as_secs() / 60;
        println!("  Connected   {}:{:02} h", minutes / 60, minutes % 60);
        println!("  Address     {} on {}", network.address, network.interface);
        match &network.routes {
            None => println!("  Networks    all traffic"),
            Some(routes) => println!("  Networks    {}", join(routes)),
        }
        println!("  DNS         {}", join(&network.dns));
    }
    Ok(())
}

pub fn list() -> Result<()> {
    let profiles = ProfileStore::open_default()?.load()?;
    if profiles.is_empty() {
        println!("No connections yet. Add one with “univpn add” or “univpn import”.");
    }
    for profile in profiles {
        println!("{}  {}", profile.name, profile.address());
    }
    Ok(())
}

pub fn add(args: AddArgs) -> Result<()> {
    let store = ProfileStore::open_default()?;
    let mut profiles = store.load()?;
    if profiles.iter().any(|profile| profile.name == args.name) {
        bail!("A connection named “{}” already exists.", args.name);
    }
    let mut profile = Profile::new(args.name, args.gateway);
    profile.port = args.port;
    profile.username = args.username;
    profile.fingerprint = args.fingerprint;
    profile.override_local_networks = args.override_local_networks;
    if let Some(path) = args.certificate {
        let path = path
            .canonicalize()
            .with_context(|| format!("Can’t find {}", path.display()))?;
        profile.certificate = Some(path);
    }
    profile.validate()?;
    println!("Added “{}”.", profile.name);
    profiles.push(profile);
    Ok(store.save(&profiles)?)
}

pub fn remove(runtime: &Runtime, name: &str) -> Result<()> {
    let store = ProfileStore::open_default()?;
    let mut profiles = store.load()?;
    let ix = find(&profiles, Some(name))?;
    let profile = profiles.remove(ix);
    store.save(&profiles)?;
    if profile.has_saved_passwords
        && let Err(error) =
            runtime.block_on(async { Secrets::open().await?.forget(profile.id).await })
    {
        eprintln!("The saved passwords weren’t deleted. {error}");
    }
    println!("Deleted “{}”.", profile.name);
    Ok(())
}

pub fn import() -> Result<()> {
    let store = ProfileStore::open_default()?;
    let mut profiles = store.load()?;
    let known: Vec<_> = profiles
        .iter()
        .map(|profile| profile.name.clone())
        .collect();
    let new: Vec<_> = import_legacy(&store)
        .into_iter()
        .filter(|profile| !known.contains(&profile.name))
        .collect();
    if new.is_empty() {
        println!("Nothing new to import from ~/UniVPN/config.");
        return Ok(());
    }
    for profile in &new {
        println!("Imported “{}”.", profile.name);
    }
    profiles.extend(new);
    Ok(store.save(&profiles)?)
}

pub fn check(runtime: &Runtime, name: Option<&str>) -> Result<()> {
    let profiles = ProfileStore::open_default()?.load()?;
    let profile = &profiles[find(&profiles, name)?];
    match runtime.block_on(gateway(profile).greet()) {
        Ok(method) => {
            println!("{} presents the certificate you trust.", profile.address());
            println!(
                "Sign-in: {}",
                match method {
                    AuthMethod::Password => "username and password",
                    AuthMethod::Certificate => "certificate",
                    AuthMethod::CertificateChallenge => "certificate and its account’s password",
                    AuthMethod::CertificateAndPassword => "certificate, username and password",
                }
            );
            Ok(())
        }
        Err(Failure::UntrustedGateway { certificate }) => {
            println!("{} isn’t trusted yet.", profile.address());
            print_certificate(&certificate);
            Ok(())
        }
        Err(failure) => {
            if let Failure::GatewayChanged { certificate } = &failure {
                print_certificate(certificate);
            }
            Err(failure.into())
        }
    }
}

fn gateway(profile: &Profile) -> Gateway {
    Gateway {
        host: profile.gateway.clone(),
        port: profile.port,
        fingerprint: profile.fingerprint,
    }
}

fn find(profiles: &[Profile], name: Option<&str>) -> Result<usize> {
    match (name, profiles) {
        (Some(name), _) => profiles
            .iter()
            .position(|profile| profile.name == name)
            .with_context(|| format!("There is no connection named “{name}”.")),
        (None, [_]) => Ok(0),
        (None, []) => bail!("Add a connection first with “univpn add” or “univpn import”."),
        (None, _) => bail!("Name the connection to use; “univpn list” shows them."),
    }
}

fn print_certificate(certificate: &ServerCertificate) {
    println!("  Name         {}", certificate.name);
    println!("  Issued by    {}", certificate.issuer);
    println!("  Fingerprint  {}", certificate.fingerprint);
}

fn confirm_certificate(certificate: &ServerCertificate) -> Result<()> {
    println!("This is the first connection to this gateway. Its certificate:");
    print_certificate(certificate);
    println!("Compare the fingerprint with the one from your administrator.");
    if !io::stdin().is_terminal() {
        bail!("Trust it with “univpn add --fingerprint” or connect once from a terminal.");
    }
    print!("Trust this gateway? [y/N] ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if !matches!(answer.trim(), "y" | "Y" | "yes") {
        bail!("Not connected: the gateway isn’t trusted.");
    }
    Ok(())
}

fn ask_password(prompt: &str) -> Result<Secret> {
    Ok(Secret::new(rpassword::prompt_password(prompt)?))
}

fn service() -> Result<Client> {
    Client::connect().map_err(|error| match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => anyhow!(
            "The univpn-rs service isn’t running. Start it with “sudo systemctl start univpn”, \
             or install it with “sudo univpn install”."
        ),
        _ => anyhow!("Can’t talk to the univpn-rs service: {error}"),
    })
}

fn next_status(client: &mut Client) -> Result<Status> {
    loop {
        let event = client.next_event().map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                anyhow!("The univpn-rs service refused this user or stopped.")
            } else {
                anyhow!("The univpn-rs service sent an unexpected answer: {error}")
            }
        })?;
        if let Event::Status(status) = event {
            return Ok(*status);
        }
    }
}

fn join(items: &[impl ToString]) -> String {
    let items: Vec<_> = items.iter().map(ToString::to_string).collect();
    items.join(", ")
}

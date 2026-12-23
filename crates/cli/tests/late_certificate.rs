//! Some gateways greet everyone the same way and ask for the client
//! certificate only once they have read the sign-in request, by starting a
//! second handshake inside the first. `openssl s_server` can play that part.

use std::{
    io::{Read, Write as _},
    net::TcpListener,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use univpn_core::{Failure, Secret, identity::Identity, session::Gateway, wire::AuthMethod};
use univpn_mock_gateway::client_certificate;

const PASSWORD: &str = "correct horse";

/// A successful reply: every field is zero except the user's number.
fn login_reply() -> Vec<u8> {
    let mut reply = vec![0; univpn_core::wire::LOGIN_REPLY_LEN];
    reply[..4].fill(0xf0);
    reply[4 + 0x28 + 3] = 7;
    reply
}

#[test]
fn a_certificate_can_be_asked_for_after_the_sign_in_request() {
    let folder = tempfile::tempdir().unwrap();
    let (certificate, key) = (folder.path().join("c.pem"), folder.path().join("k.pem"));
    let made = Command::new("openssl")
        .args([
            "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=late",
        ])
        .arg("-out")
        .arg(&certificate)
        .arg("-keyout")
        .arg(&key)
        .stderr(Stdio::null())
        .status()
        .expect("the openssl program");
    assert!(made.success());
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut server = Command::new("openssl")
        .args([
            "s_server",
            "-tls1_2",
            "-state",
            // Leaves tickets as the only way to resume a session.
            "-no_cache",
            "-naccept",
            "2",
            "-accept",
        ])
        .arg(format!("127.0.0.1:{port}"))
        .arg("-cert")
        .arg(&certificate)
        .arg("-key")
        .arg(&key)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = server.stdin.take().unwrap();
    let (sender, printed) = mpsc::channel();
    let outputs: [Box<dyn Read + Send>; 2] = [
        Box::new(server.stdout.take().unwrap()),
        Box::new(server.stderr.take().unwrap()),
    ];
    for mut output in outputs {
        let sender = sender.clone();
        thread::spawn(move || {
            let mut chunk = [0; 4096];
            while let Ok(read @ 1..) = output.read(&mut chunk) {
                let _ = sender.send(String::from_utf8_lossy(&chunk[..read]).into_owned());
            }
        });
    }
    let wait_for = |text: &str| {
        let mut log = String::new();
        while !log.contains(text) {
            match printed.recv_timeout(Duration::from_secs(5)) {
                Ok(more) => log.push_str(&more),
                Err(_) => panic!("no “{text}” in: {log}"),
            }
        }
    };
    wait_for("ACCEPT");

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut gateway = Gateway {
        host: "127.0.0.1".into(),
        port,
        fingerprint: None,
    };
    let Err(Failure::UntrustedGateway { certificate }) = runtime.block_on(gateway.greet()) else {
        panic!("the server’s certificate can’t be known yet");
    };
    gateway.fingerprint = Some(certificate.fingerprint);
    let pkcs12 = client_certificate("").unwrap();
    let (identity, _) = Identity::from_pkcs12(&pkcs12, &Secret::default()).unwrap();
    let signing_in = runtime.spawn(async move {
        let method = AuthMethod::CertificateChallenge;
        gateway
            .sign_in(method, "", &Secret::new(PASSWORD), Some(&identity))
            .await
    });
    wait_for("netextensionlogin.html");
    // “R” starts the second handshake and asks for the client certificate.
    input.write_all(b"R\n").unwrap();
    // Only a client that sent one proves that it has the key.
    wait_for("read certificate verify");
    input.write_all(&login_reply()).unwrap();
    let login = runtime.block_on(signing_in).unwrap().unwrap();
    assert_eq!(login.user_id, 7);
    server.kill().unwrap();
    server.wait().unwrap();
}

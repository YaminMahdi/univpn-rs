//! Installing and removing the programs, the service and the menu entry.

use std::{
    env, fs, io,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context as _, Result, bail};

const PROGRAMS: &str = "/usr/local/bin";
const SERVICE: &str = "/etc/systemd/system/univpn.service";
const MENU_ENTRY: &str = "/usr/local/share/applications/univpn.desktop";
const ICONS: &str = "/usr/local/share/icons/hicolor/scalable";
/// Left by the previous version's `install.sh`: an icon that would hide the
/// new one, and an entry that starts the old client at login.
const REPLACED: [&str; 2] = [
    "/usr/local/share/icons/hicolor/128x128/apps/univpn.png",
    "/etc/xdg/autostart/univpn.desktop",
];

const SERVICE_UNIT: &str = include_str!("../../../packaging/univpn.service");
const DESKTOP_FILE: &str = include_str!("../../../packaging/univpn.desktop");
const ICON_FILES: [(&str, &str); 4] = [
    (
        "apps/univpn.svg",
        include_str!("../../../packaging/univpn.svg"),
    ),
    (
        "status/univpn-connected-symbolic.svg",
        include_str!("../../../packaging/univpn-connected-symbolic.svg"),
    ),
    (
        "status/univpn-connecting-symbolic.svg",
        include_str!("../../../packaging/univpn-connecting-symbolic.svg"),
    ),
    (
        "status/univpn-disconnected-symbolic.svg",
        include_str!("../../../packaging/univpn-disconnected-symbolic.svg"),
    ),
];

pub fn install() -> Result<()> {
    let user = invoking_user()?;
    let this = env::current_exe()?;
    let desktop = this.with_file_name("univpn-desktop");
    if !desktop.is_file() {
        bail!(
            "Build the desktop application first: {} is missing.",
            desktop.display()
        );
    }
    // Stopped first: a running program's file can't be replaced in place.
    if Path::new(SERVICE).exists() {
        systemctl(&["stop", "univpn.service"])?;
    }
    copy_program(&this, "univpn")?;
    copy_program(&desktop, "univpn-desktop")?;
    write(SERVICE, &service_unit(user))?;
    write(MENU_ENTRY, DESKTOP_FILE)?;
    for (name, icon) in ICON_FILES {
        write(&format!("{ICONS}/{name}"), icon)?;
    }
    for path in REPLACED {
        remove(path)?;
    }
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "--now", "univpn.service"])?;
    println!("Installed. Open UniVPN from the application menu or run “univpn connect”.");
    Ok(())
}

pub fn uninstall() -> Result<()> {
    require_root("uninstall")?;
    systemctl(&["disable", "--now", "univpn.service"]).ok();
    for path in [SERVICE, MENU_ENTRY] {
        remove(path)?;
    }
    for (name, _) in ICON_FILES {
        remove(Path::new(ICONS).join(name))?;
    }
    for program in ["univpn", "univpn-desktop"] {
        remove(Path::new(PROGRAMS).join(program))?;
    }
    systemctl(&["daemon-reload"])?;
    println!("Uninstalled. Your connections stay in ~/.config/univpn.");
    Ok(())
}

fn require_root(command: &str) -> Result<()> {
    // The owner of /proc/self is the process's effective user.
    use std::os::unix::fs::MetadataExt as _;
    if fs::metadata("/proc/self")?.uid() != 0 {
        bail!("Run this as root: sudo univpn {command}");
    }
    Ok(())
}

/// The person who may control the service: the one who called sudo or pkexec.
fn invoking_user() -> Result<u32> {
    require_root("install")?;
    let uid = env::var("SUDO_UID").or_else(|_| env::var("PKEXEC_UID"));
    match uid.ok().and_then(|uid| uid.parse().ok()) {
        Some(uid) if uid != 0 => Ok(uid),
        _ => bail!("Run this with sudo from your own account, so UniVPN knows who may use it."),
    }
}

fn service_unit(user: u32) -> String {
    SERVICE_UNIT.replace("@UID@", &user.to_string())
}

fn copy_program(source: &Path, name: &str) -> Result<()> {
    let target = Path::new(PROGRAMS).join(name);
    if source.canonicalize()? == target.canonicalize().unwrap_or_default() {
        return Ok(());
    }
    // A new file and a rename, so a desktop that is still open keeps working.
    let temporary: PathBuf = target.with_extension("new");
    fs::copy(source, &temporary)
        .and_then(|_| fs::set_permissions(&temporary, fs::Permissions::from_mode(0o755)))
        .and_then(|()| fs::rename(&temporary, &target))
        .with_context(|| format!("install {}", target.display()))
}

fn write(path: &str, contents: &str) -> Result<()> {
    let path = Path::new(path);
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    fs::write(path, contents).with_context(|| format!("write {}", path.display()))
}

fn remove(path: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

fn systemctl(arguments: &[&str]) -> Result<()> {
    let status = Command::new("systemctl").args(arguments).status()?;
    if !status.success() {
        bail!("systemctl {} failed", arguments.join(" "));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_service_names_its_user() {
        assert!(service_unit(1000).contains("service --allow-user 1000\n"));
    }
}

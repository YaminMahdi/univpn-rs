//! Installing and removing the programs, the service and the menu entry.

use std::{
    env, fs, io,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context as _, Result, bail};

// The same places a distribution package puts them, so `install` run from a
// package changes nothing but the service.
const PROGRAMS: &str = "/usr/bin";
const SERVICE: &str = "/etc/systemd/system/univpn.service";
const MENU_ENTRY: &str = "/usr/share/applications/univpn.desktop";
const ICONS: &str = "/usr/share/icons/hicolor/scalable";
/// Left by earlier versions: their copies under /usr/local, their icons, and
/// an entry that starts the original client at login.
const REPLACED: [&str; 13] = [
    "/usr/local/bin/univpn",
    "/usr/local/bin/univpn-desktop",
    "/usr/local/share/applications/univpn.desktop",
    "/usr/local/share/icons/hicolor/scalable/apps/univpn-rs.svg",
    "/usr/local/share/icons/hicolor/scalable/status/univpn-rs-connected-symbolic.svg",
    "/usr/local/share/icons/hicolor/scalable/status/univpn-rs-connecting-symbolic.svg",
    "/usr/local/share/icons/hicolor/scalable/status/univpn-rs-disconnected-symbolic.svg",
    "/usr/local/share/icons/hicolor/scalable/apps/univpn.svg",
    "/usr/local/share/icons/hicolor/scalable/status/univpn-connected-symbolic.svg",
    "/usr/local/share/icons/hicolor/scalable/status/univpn-connecting-symbolic.svg",
    "/usr/local/share/icons/hicolor/scalable/status/univpn-disconnected-symbolic.svg",
    "/usr/local/share/icons/hicolor/128x128/apps/univpn.png",
    "/etc/xdg/autostart/univpn.desktop",
];

const SERVICE_UNIT: &str = include_str!("../../../packaging/univpn.service");
const DESKTOP_FILE: &str = include_str!("../../../packaging/univpn.desktop");
const ICON_FILES: [(&str, &str); 4] = [
    (
        "apps/univpn-rs.svg",
        include_str!("../../../packaging/univpn-rs.svg"),
    ),
    (
        "status/univpn-rs-connected-symbolic.svg",
        include_str!("../../../packaging/univpn-rs-connected-symbolic.svg"),
    ),
    (
        "status/univpn-rs-connecting-symbolic.svg",
        include_str!("../../../packaging/univpn-rs-connecting-symbolic.svg"),
    ),
    (
        "status/univpn-rs-disconnected-symbolic.svg",
        include_str!("../../../packaging/univpn-rs-disconnected-symbolic.svg"),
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
    println!(
        "Installed. Open UniVPN Rust Client from the application menu or run “univpn connect”."
    );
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
        _ => bail!("Run this with sudo from your own account, so univpn-rs knows who may use it."),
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
    replace(&target, 0o755, |new| fs::copy(source, new).map(drop))
}

fn write(path: &str, contents: &str) -> Result<()> {
    let path = Path::new(path);
    // A package already put it there: leave its file as the package made it.
    if fs::read(path).is_ok_and(|old| old == contents.as_bytes()) {
        return Ok(());
    }
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    replace(path, 0o644, |new| fs::write(new, contents))
}

/// Puts a new file in the place of the old one instead of writing over it. A
/// program that is still running keeps its own, and the folder's time changes:
/// Plasma goes by that to notice a menu entry with other contents.
fn replace(target: &Path, mode: u32, create: impl FnOnce(&Path) -> io::Result<()>) -> Result<()> {
    let temporary: PathBuf = target.with_extension("new");
    create(&temporary)
        .and_then(|()| fs::set_permissions(&temporary, fs::Permissions::from_mode(mode)))
        .and_then(|()| fs::rename(&temporary, target))
        .with_context(|| format!("install {}", target.display()))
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

    #[test]
    fn a_replaced_file_changes_its_folder() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("univpn.desktop");
        fs::write(&path, "old").unwrap();
        let long_ago = std::time::SystemTime::UNIX_EPOCH;
        let modified = || fs::metadata(folder.path()).unwrap().modified().unwrap();
        fs::File::open(folder.path())
            .and_then(|it| it.set_modified(long_ago))
            .unwrap();
        assert_eq!(modified(), long_ago);

        write(path.to_str().unwrap(), "new").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        assert!(modified() > long_ago);
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_file_with_the_same_contents_is_left_alone() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("univpn.desktop");
        fs::write(&path, "same").unwrap();
        let long_ago = std::time::SystemTime::UNIX_EPOCH;
        fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|it| it.set_modified(long_ago))
            .unwrap();

        write(path.to_str().unwrap(), "same").unwrap();
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), long_ago);
    }
}

# UniVPN

A VPN client for UniVPN and Huawei SSL VPN gateways on Linux, written in Rust.
It has a desktop application built with [GPUI Kit](https://gpui-kit.com), a
command line, and a small background service that owns the tunnel. It contains
no code or files of the original client, which stays on the `main` branch.

## Install

You need Rust 1.95 or newer, a C compiler, and the development files of OpenSSL,
libxcb and libxkbcommon (with its X11 part). The service needs systemd.

```bash
cargo build --release -p univpn-desktop
cargo build --release -p univpn
sudo target/release/univpn install
```

`install` copies `univpn` and `univpn-desktop` to `/usr/local/bin`, adds the menu
entry and icons, and starts `univpn.service`. Only root and the account that ran
`sudo` can control the service.

`sudo univpn uninstall` removes all of that and keeps your saved connections.

If you had the original client installed from this repository, `install` replaces
its icon and its start-at-login entry. The rest of it stays in `/opt/UniVPN`
until you run its own `uninstall.sh`. Don't connect with both at once.

### Try it without installing

Run the service in a terminal and leave it open:

```bash
sudo target/release/univpn service --allow-user $(id -u)
```

Then start `target/release/univpn-desktop` in another terminal. `Ctrl+C` in the
first one ends the connection and restores routes and name servers.

## Use

Open **UniVPN** from the application menu and add a connection. Closing the
window leaves the connection up and the tray icon in place. The menu in the
sidebar has the theme and *Start at login*.

| Shortcut     | Action                      |
| ------------ | --------------------------- |
| `Ctrl+N`     | New connection              |
| `Ctrl+E`     | Edit the shown connection   |
| `Ctrl+Enter` | Connect or disconnect       |
| `Ctrl+W`     | Close the window            |
| `Ctrl+Q`     | Disconnect and quit         |

From a terminal:

```bash
univpn import                 # copy connections from the original client
univpn add Office --gateway vpn.example.com --certificate ~/office.p12
univpn check Office           # show the gateway's certificate and sign-in method
univpn connect Office --save  # save the password once it has worked
univpn status
univpn disconnect
```

For scripts, `univpn connect --password-stdin` reads the password from standard
input and `univpn status --json` prints the state as JSON.

## How it behaves

- **The gateway's certificate is checked before anything is sent.** You compare
  its fingerprint on the first connection. If it changes later, the connection
  stops until you accept the new one.
- **A rejected password is never sent again on its own**, because many gateways
  lock the account after a few attempts.
- **A dropped connection comes back by itself**, unless you turn that off for the
  connection or the gateway ended the session.
- **Passwords are stored only in the desktop's password store** (KWallet, GNOME
  Keyring), and only when you ask for it. Everything else is in
  `~/.config/univpn/connections.toml`.
- **Routes and name servers are undone when the connection ends.** Name servers
  go to systemd-resolved where it runs, otherwise to `/etc/resolv.conf`.

## What it doesn't support

- Gateways with the newer V1 protocol. UniVPN recognizes them and says so.
- L2TP over IPsec, the Chinese GM/T cipher suites, UDP transport, and sign-in
  with text message or one-time codes.
- Changing an expired password.
- IPv6 inside the tunnel, and gateways that hand out addresses by DHCP.

## Development

| Crate                                        | Contents                                                          |
| -------------------------------------------- | ----------------------------------------------------------------- |
| [`crates/core`](crates/core)                 | Protocol, certificates, saved connections, messages to the service |
| [`crates/cli`](crates/cli)                   | The `univpn` program: command line, service and installer         |
| [`crates/desktop`](crates/desktop)           | The `univpn-desktop` application                                  |
| [`crates/mock-gateway`](crates/mock-gateway) | A gateway for the tests, which also runs on its own               |

```bash
cargo test -p univpn-core
cargo test -p univpn          # real tunnels in private network namespaces
cargo test -p univpn-desktop  # the interface, without a window
```

The `univpn` tests need unprivileged user namespaces and the `openssl` program;
they touch neither your network nor a real gateway.

To try the interface by hand without a gateway of your own, run
`univpn-mock-gateway`. The `driver` feature of `univpn-desktop` lets a script
click and type in the running application; see the
[GPUI Kit driver](https://gpui-kit.com/docs/driver.md).

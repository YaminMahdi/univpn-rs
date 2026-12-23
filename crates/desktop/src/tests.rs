//! The real window, driven by clicks and keys. The service is a socket the
//! test reads, passwords stay in memory, and files go to a temporary folder.

use std::{
    io::{BufRead as _, BufReader},
    net::Ipv4Addr,
    os::unix::net::UnixListener,
    slice,
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, Entity, TestAppContext, Window, WindowBounds,
    WindowOptions, px, size, test::TestWindowExt as _,
};
use tempfile::TempDir;
use univpn_core::{
    Failure, Secret,
    ipc::{ActiveNetwork, ConnectRequest, Connection, Event, Phase, Request, Status, Traffic},
    profile::{Profile, ProfileStore},
    secrets::SecretKind,
    tls::{Fingerprint, ServerCertificate},
};

use crate::{
    application::{self, Application},
    connections::{Connections, Notice},
    panel::Shape,
    passwords::Passwords,
    preferences::Preferences,
    service::{Availability, Update},
    tray::Command,
    workspace::Workspace,
};

struct Bench {
    connections: Entity<Connections>,
    window: AnyWindowHandle,
    service: UnixListener,
    passwords: Passwords,
    folder: TempDir,
}

impl Bench {
    async fn new(profiles: &[Profile], cx: &mut TestAppContext) -> Self {
        Self::shaped(Shape::Window, profiles, cx).await
    }

    async fn shaped(shape: Shape, profiles: &[Profile], cx: &mut TestAppContext) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join("service.sock");
        let service = UnixListener::bind(&socket).unwrap();
        service.set_nonblocking(true).unwrap();
        let store = ProfileStore::at(folder.path().join("connections.toml"));
        store.save(profiles).unwrap();
        let passwords = Passwords::Memory(Default::default());
        let connections = cx.update(|cx| {
            crate::panel_frame::init(gpui_kit::init, cx);
            application::bind_keys(cx);
            cx.set_global(Preferences::default());
            cx.new(|cx| {
                let mut connections = Connections::new(store, passwords.clone(), socket);
                connections.apply(Update::Availability(Availability::Online), cx);
                connections
            })
        });
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                Default::default(),
                size(px(360.), px(480.)),
            ))),
            ..Default::default()
        };
        let state = connections.clone();
        let (window, _) = cx
            .update(|cx| {
                gpui_kit::open_window(options, cx, move |window, cx| {
                    cx.new(|cx| Workspace::new(state, shape, window, cx))
                })
            })
            .await
            .unwrap();
        cx.run_until_parked();
        Self {
            connections,
            window,
            service,
            passwords,
            folder,
        }
    }

    /// Works in the window, then lets everything it started finish.
    fn ui<R>(&self, cx: &mut TestAppContext, work: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        let result = cx
            .update_window(self.window, |_, window, cx| {
                window.render_frame(cx);
                work(window, cx)
            })
            .unwrap();
        cx.run_until_parked();
        result
    }

    fn click(&self, id: &'static str, cx: &mut TestAppContext) {
        self.ui(cx, |window, cx| window.click(id, cx));
    }

    fn reports(&self, status: Status, cx: &mut TestAppContext) {
        self.connections.update(cx, |connections, cx| {
            connections.apply(Update::Event(Event::Status(Box::new(status))), cx);
            cx.notify();
        });
        cx.run_until_parked();
    }

    /// The oldest request the service hasn't seen yet.
    fn request(&self) -> Option<Request> {
        let (stream, _) = self.service.accept().ok()?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        Some(serde_json::from_str(&line).unwrap())
    }

    fn connect_request(&self) -> ConnectRequest {
        match self.request() {
            Some(Request::Connect(request)) => *request,
            other => panic!("expected a connection, got {other:?}"),
        }
    }

    fn saved(&self) -> Vec<Profile> {
        ProfileStore::at(self.folder.path().join("connections.toml"))
            .load()
            .unwrap()
    }

    fn has_dialog(&self, cx: &mut TestAppContext) -> bool {
        self.ui(cx, |window, _| window.try_find("surface").is_some())
    }
}

fn office() -> Profile {
    Profile {
        fingerprint: Some(Fingerprint::of(b"gateway")),
        ..Profile::new("Office", "vpn.example.org")
    }
}

fn status(profile: &Profile, phase: Phase, failure: Option<Failure>) -> Status {
    let network = (phase == Phase::Connected).then(|| ActiveNetwork {
        since: 0,
        interface: "univpn0".into(),
        address: Ipv4Addr::new(192, 0, 2, 42),
        routes: None,
        dns: vec![],
    });
    Status {
        phase,
        connection: Some(Connection {
            profile: profile.id,
            name: profile.name.clone(),
            gateway: profile.gateway.clone(),
            network,
            traffic: Traffic::default(),
        }),
        failure,
    }
}

fn certificate() -> ServerCertificate {
    ServerCertificate {
        fingerprint: Fingerprint::of(b"new gateway"),
        name: "vpn.example.org".into(),
        issuer: "Example CA".into(),
        expires: 2_000_000_000,
    }
}

#[gpui_kit::test]
async fn enter_connects_and_the_same_button_disconnects(cx: &mut TestAppContext) {
    let office = office();
    let bench = Bench::new(slice::from_ref(&office), cx).await;
    bench.ui(cx, |window, cx| {
        assert_eq!(window.find("toggle-connection").label(), Some("Connect"));
        window.press("enter", cx);
    });
    let request = bench.connect_request();
    assert_eq!(request.gateway, "vpn.example.org");
    assert_eq!(request.fingerprint, office.fingerprint);

    bench.reports(status(&office, Phase::SigningIn, None), cx);
    bench.ui(cx, |window, _| {
        assert_eq!(window.find("toggle-connection").label(), Some("Cancel"));
        assert_eq!(window.find("connection-state").label(), Some("Signing in…"));
    });
    bench.reports(status(&office, Phase::Connected, None), cx);
    bench.ui(cx, |window, _| {
        assert_eq!(window.find("connection-state").label(), Some("Connected"));
        assert_eq!(window.find("toggle-connection").label(), Some("Disconnect"));
    });
    bench.click("toggle-connection", cx);
    assert!(matches!(bench.request(), Some(Request::Disconnect)));
}

#[gpui_kit::test]
async fn a_password_is_asked_for_once_and_saved_after_it_worked(cx: &mut TestAppContext) {
    let office = office();
    let bench = Bench::new(slice::from_ref(&office), cx).await;
    let account = SecretKind::Account;
    bench.click("toggle-connection", cx);
    assert!(bench.connect_request().password.is_empty());
    let failure = Some(Failure::PasswordRequired);
    bench.reports(status(&office, Phase::Disconnected, failure), cx);
    assert!(bench.has_dialog(cx));

    // An empty answer is refused in place.
    bench.ui(cx, |window, cx| window.press("enter", cx));
    assert!(bench.has_dialog(cx));
    assert!(bench.request().is_none());
    bench.ui(cx, |window, cx| {
        assert_eq!(window.find("password").focused(), Some(true));
        window.input("correct horse", cx);
        window.press("enter", cx);
    });
    assert_eq!(bench.connect_request().password.expose(), "correct horse");
    assert!(bench.passwords.get(office.id, account).await.is_none());

    bench.reports(status(&office, Phase::Connected, None), cx);
    let saved = bench.passwords.get(office.id, account).await;
    assert_eq!(saved, Some(Secret::new("correct horse")));
    assert!(bench.saved()[0].has_saved_passwords);
    bench.reports(status(&office, Phase::Disconnected, None), cx);
    bench.click("toggle-connection", cx);
    assert_eq!(bench.connect_request().password.expose(), "correct horse");
}

#[gpui_kit::test]
async fn a_rejected_password_is_not_sent_again_on_its_own(cx: &mut TestAppContext) {
    let office = office();
    let bench = Bench::new(slice::from_ref(&office), cx).await;
    bench.click("toggle-connection", cx);
    bench.connect_request();
    let failure = Some(Failure::Rejected { code: -1 });
    bench.reports(status(&office, Phase::Disconnected, failure), cx);
    assert!(!bench.has_dialog(cx), "the problem shows in place first");
    assert!(bench.request().is_none());

    bench.click("recover", cx);
    assert!(bench.has_dialog(cx));
    bench.ui(cx, |window, cx| window.press("escape", cx));
    assert!(bench.request().is_none(), "dismissing gives up");
    bench.ui(cx, |window, _| {
        assert_eq!(window.find("toggle-connection").label(), Some("Connect"));
    });
}

#[gpui_kit::test]
async fn an_unknown_gateway_is_trusted_only_when_accepted(cx: &mut TestAppContext) {
    let office = Profile::new("Office", "vpn.example.org");
    let bench = Bench::new(slice::from_ref(&office), cx).await;
    let untrusted = || {
        let certificate = certificate();
        status(
            &office,
            Phase::Disconnected,
            Some(Failure::UntrustedGateway { certificate }),
        )
    };
    bench.click("toggle-connection", cx);
    bench.connect_request();
    bench.reports(untrusted(), cx);
    assert!(bench.has_dialog(cx));
    bench.ui(cx, |window, cx| window.press("escape", cx));
    assert_eq!(bench.saved()[0].fingerprint, None);

    bench.click("toggle-connection", cx);
    bench.connect_request();
    bench.reports(untrusted(), cx);
    bench.click("confirm", cx);
    assert_eq!(
        bench.saved()[0].fingerprint,
        Some(certificate().fingerprint)
    );
    let request = bench.connect_request();
    assert_eq!(request.fingerprint, Some(certificate().fingerprint));
}

#[gpui_kit::test]
async fn a_changed_certificate_waits_for_the_user(cx: &mut TestAppContext) {
    let office = office();
    let bench = Bench::new(slice::from_ref(&office), cx).await;
    bench.click("toggle-connection", cx);
    bench.connect_request();
    let certificate = certificate();
    let failure = Some(Failure::GatewayChanged { certificate });
    bench.reports(status(&office, Phase::Disconnected, failure), cx);
    assert!(!bench.has_dialog(cx));
    bench.click("recover", cx);
    assert!(bench.has_dialog(cx));
    assert_eq!(bench.saved(), [office]);
}

#[gpui_kit::test]
async fn connections_made_elsewhere_ask_nothing_here(cx: &mut TestAppContext) {
    let office = office();
    let bench = Bench::new(slice::from_ref(&office), cx).await;
    let failure = Some(Failure::PasswordRequired);
    bench.reports(status(&office, Phase::Disconnected, failure), cx);
    assert!(!bench.has_dialog(cx));
}

#[gpui_kit::test]
async fn a_lost_connection_is_announced(cx: &mut TestAppContext) {
    let office = office();
    let bench = Bench::new(slice::from_ref(&office), cx).await;
    let notices = |cx: &mut TestAppContext| {
        bench
            .connections
            .update(cx, |connections, _| connections.take_notices())
    };
    bench.reports(status(&office, Phase::Connected, None), cx);
    bench.reports(status(&office, Phase::Disconnected, None), cx);
    assert_eq!(notices(cx), []);
    bench.reports(status(&office, Phase::Connected, None), cx);
    let kicked = Some(Failure::Kicked);
    bench.reports(status(&office, Phase::Disconnected, kicked), cx);
    assert!(matches!(&notices(cx)[..], [Notice::Lost { name, .. }] if name == "Office"));
}

#[gpui_kit::test]
async fn a_failed_attempt_is_announced_only_when_it_was_ours(cx: &mut TestAppContext) {
    let office = office();
    let bench = Bench::new(slice::from_ref(&office), cx).await;
    let notices = |cx: &mut TestAppContext| {
        bench
            .connections
            .update(cx, |connections, _| connections.take_notices())
    };
    let unreachable = || {
        let reason = "timed out".into();
        status(
            &office,
            Phase::Disconnected,
            Some(Failure::Unreachable { reason }),
        )
    };
    bench.reports(unreachable(), cx);
    assert_eq!(notices(cx), []);
    bench.click("toggle-connection", cx);
    bench.connect_request();
    bench.reports(unreachable(), cx);
    assert!(matches!(&notices(cx)[..], [Notice::NotConnected { name, .. }] if name == "Office"));
}

#[gpui_kit::test]
async fn a_first_connection_is_added_through_the_form(cx: &mut TestAppContext) {
    let bench = Bench::new(&[], cx).await;
    bench.click("welcome-new", cx);
    bench.ui(cx, |window, cx| {
        assert_eq!(window.find("name").focused(), Some(true));
        window.input("Office", cx);
        window.click("gateway", cx);
        window.input("https://vpn.example.org", cx);
        window.press("enter", cx);
    });
    assert_eq!(bench.saved(), [], "an address with a scheme is refused");
    bench.ui(cx, |window, cx| {
        assert_eq!(window.find("gateway").focused(), Some(true));
        window.press("ctrl-a", cx);
        window.input("vpn.example.org", cx);
        window.press("enter", cx);
    });
    let saved = bench.saved();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].address(), "vpn.example.org");
    bench.ui(cx, |window, _| {
        assert_eq!(window.find("toggle-connection").focused(), Some(true));
    });
}

#[gpui_kit::test]
async fn unsaved_changes_are_not_lost_silently(cx: &mut TestAppContext) {
    let office = office();
    let bench = Bench::new(slice::from_ref(&office), cx).await;
    bench.ui(cx, |window, cx| window.press("ctrl-e", cx));
    bench.ui(cx, |window, cx| window.input(" two", cx));
    bench.ui(cx, |window, cx| window.press("escape", cx));
    assert!(bench.has_dialog(cx));
    bench.ui(cx, |window, cx| window.click("cancel", cx));
    bench.ui(cx, |window, cx| {
        assert!(window.try_find("name").is_some(), "keeps editing");
        window.press("escape", cx);
    });
    bench.click("ok", cx);
    bench.ui(cx, |window, _| assert!(window.try_find("name").is_none()));
    assert_eq!(bench.saved(), [office]);
}

#[gpui_kit::test]
async fn another_gateway_must_be_trusted_again(cx: &mut TestAppContext) {
    let bench = Bench::new(&[office()], cx).await;
    bench.ui(cx, |window, cx| window.press("ctrl-e", cx));
    bench.ui(cx, |window, cx| {
        window.click("gateway", cx);
        window.press("ctrl-a", cx);
        window.input("other.example.org", cx);
        window.press("enter", cx);
    });
    let saved = bench.saved();
    assert_eq!(saved[0].gateway, "other.example.org");
    assert_eq!(saved[0].fingerprint, None);
}

#[gpui_kit::test]
async fn deleting_ends_the_connection_and_forgets_its_password(cx: &mut TestAppContext) {
    let office = Profile {
        has_saved_passwords: true,
        ..office()
    };
    let bench = Bench::new(slice::from_ref(&office), cx).await;
    let account = SecretKind::Account;
    let secret = Secret::new("correct horse");
    bench
        .passwords
        .set(office.id, account, "Office", &secret)
        .await
        .unwrap();
    bench.reports(status(&office, Phase::Connected, None), cx);

    bench.ui(cx, |window, cx| {
        window.dispatch_action(Box::new(crate::connection_row::DeleteConnection), cx);
    });
    assert!(bench.has_dialog(cx));
    assert_eq!(bench.saved().len(), 1);
    bench.click("ok", cx);
    assert_eq!(bench.saved(), []);
    assert!(matches!(bench.request(), Some(Request::Disconnect)));
    assert!(bench.passwords.get(office.id, account).await.is_none());
    bench.ui(cx, |window, _| {
        assert!(window.try_find("welcome-new").is_some())
    });
}

#[gpui_kit::test]
async fn nothing_connects_while_the_service_is_stopped(cx: &mut TestAppContext) {
    let bench = Bench::new(&[office()], cx).await;
    bench.connections.update(cx, |connections, cx| {
        connections.apply(Update::Availability(Availability::Stopped), cx);
        cx.notify();
    });
    cx.run_until_parked();
    bench.ui(cx, |window, cx| {
        assert_eq!(window.find("toggle-connection").disabled(), Some(true));
        assert!(window.try_find("start-service").is_some());
        window.press("ctrl-enter", cx);
    });
    assert!(bench.request().is_none());
}

#[gpui_kit::test]
async fn the_tray_icon_opens_and_closes_the_window(cx: &mut TestAppContext) {
    let bench = Bench::new(&[office()], cx).await;
    cx.update_window(bench.window, |_, window, _| window.remove_window())
        .unwrap();
    let (_commands, received) = async_channel::unbounded();
    let connections = bench.connections.clone();
    let application = cx.update(|cx| {
        let application = cx.new(|cx| Application::new(connections, None, received, cx));
        Application::handle_actions(&application, cx);
        application
    });
    let click = |cx: &mut TestAppContext| {
        // Without a place: that would be saved.
        application.update(cx, |it, cx| it.run(Command::Toggle([0, 0]), cx));
        cx.run_until_parked();
        cx.windows().len()
    };
    assert_eq!(click(cx), 1);
    cx.update_window(cx.windows()[0], |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    assert_eq!(click(cx), 0);
    assert_eq!(click(cx), 0, "part of the click that closed it");
    std::thread::sleep(application::SAME_CLICK);
    assert_eq!(click(cx), 1);
}

#[gpui_kit::test]
async fn the_panel_goes_away_unless_something_is_being_entered(cx: &mut TestAppContext) {
    let bench = Bench::shaped(Shape::Panel, &[office()], cx).await;
    let work_elsewhere = |cx: &mut TestAppContext| {
        cx.update_window(bench.window, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
        gpui_kit::VisualTestContext::from_window(bench.window, cx).deactivate_window();
        cx.run_until_parked();
    };
    bench.ui(cx, |window, cx| window.press("ctrl-n", cx));
    work_elsewhere(cx);
    assert_eq!(cx.windows().len(), 1);
    bench.ui(cx, |window, cx| window.press("escape", cx));
    work_elsewhere(cx);
    assert_eq!(cx.windows().len(), 0);
}

#[gpui_kit::test]
async fn each_connection_has_its_own_commands(cx: &mut TestAppContext) {
    let (office, lab) = (office(), Profile::new("Lab", "lab.example.org"));
    let bench = Bench::new(&[office.clone(), lab.clone()], cx).await;
    bench.reports(status(&office, Phase::Connected, None), cx);
    bench.ui(cx, |window, cx| {
        let toggle = |window: &mut Window, profile: &Profile| {
            let toggle = window.within(profile.id).find("toggle-connection");
            toggle.label().map(str::to_owned)
        };
        assert_eq!(toggle(window, &office).as_deref(), Some("Disconnect"));
        assert_eq!(toggle(window, &lab).as_deref(), Some("Connect"));
        window.within(lab.id).click("toggle-connection", cx);
    });
    assert_eq!(bench.connect_request().gateway, "lab.example.org");
    // The shortcut follows the focus, which the click moved.
    bench.ui(cx, |window, cx| window.press("ctrl-e", cx));
    bench.ui(cx, |window, cx| window.press("end", cx));
    bench.ui(cx, |window, cx| window.input(" two", cx));
    bench.ui(cx, |window, cx| window.press("enter", cx));
    assert_eq!(bench.saved()[1].name, "Lab two");
}

#[gpui_kit::test]
async fn escape_goes_back_and_then_away(cx: &mut TestAppContext) {
    let bench = Bench::shaped(Shape::Panel, &[office()], cx).await;
    bench.ui(cx, |window, cx| {
        window.dispatch_action(Box::new(crate::workspace::ShowActivity), cx);
    });
    bench.ui(cx, |window, _| assert!(window.try_find("back").is_some()));
    bench.ui(cx, |window, cx| window.press("escape", cx));
    bench.ui(cx, |window, _| {
        assert_eq!(window.find("toggle-connection").focused(), Some(true));
    });
    let press = |window: gpui_kit::AnyWindowHandle, cx: &mut TestAppContext| {
        cx.simulate_keystrokes(window, "escape");
        cx.run_until_parked();
    };
    press(bench.window, cx);
    assert_eq!(cx.windows().len(), 0);
}

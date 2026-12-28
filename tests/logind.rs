//! logind power-action D-Bus tests against a private mock system bus
//! (`SPEC-DM-001` FR-DM-019).

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use foxycat_dm::logind::{PowerAction, perform_action_on};
use zbus::interface;

struct ProcessGuard(Child);

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_private_bus(config_dir: &std::path::Path) -> (ProcessGuard, String) {
    let config_path = config_dir.join("bus.conf");
    std::fs::write(
        &config_path,
        "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\" \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n<busconfig><type>session</type><listen>unix:tmpdir=/tmp</listen><auth>EXTERNAL</auth>\n<policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/><allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>\n",
    )
    .unwrap();
    let mut daemon = Command::new("dbus-daemon")
        .arg("--nofork")
        .arg("--print-address=1")
        .arg(format!("--config-file={}", config_path.display()))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("dbus-daemon must be installed");
    let mut address = String::new();
    BufReader::new(daemon.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    (ProcessGuard(daemon), address.trim().to_owned())
}

struct MockLogind {
    calls: Arc<Mutex<Vec<(String, bool)>>>,
    fail: Arc<AtomicBool>,
}

#[interface(name = "org.freedesktop.login1.Manager")]
impl MockLogind {
    #[zbus(name = "PowerOff")]
    async fn power_off(&self, interactive: bool) -> zbus::fdo::Result<()> {
        self.record("PowerOff", interactive)
    }

    #[zbus(name = "Reboot")]
    async fn reboot(&self, interactive: bool) -> zbus::fdo::Result<()> {
        self.record("Reboot", interactive)
    }

    #[zbus(name = "Suspend")]
    async fn suspend(&self, interactive: bool) -> zbus::fdo::Result<()> {
        self.record("Suspend", interactive)
    }
}

impl MockLogind {
    fn record(&self, method: &str, interactive: bool) -> zbus::fdo::Result<()> {
        self.calls
            .lock()
            .unwrap()
            .push((method.to_owned(), interactive));
        if self.fail.load(Ordering::Relaxed) {
            Err(zbus::fdo::Error::Failed("denied by polkit rule".to_owned()))
        } else {
            Ok(())
        }
    }
}

/// REQ: FR-DM-019 — shutdown/restart/suspend call the matching logind methods
/// with `interactive=false`, and denied/failed calls return an error.
#[test]
fn logind_power_actions_and_failure_path() {
    let dir = tempfile::tempdir().unwrap();
    let (_bus, address) = spawn_private_bus(dir.path());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let fail = Arc::new(AtomicBool::new(false));
    let mock = MockLogind {
        calls: Arc::clone(&calls),
        fail: Arc::clone(&fail),
    };
    zbus::block_on(async {
        let connection = zbus::connection::Builder::address(address.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();
        let registered = connection
            .object_server()
            .at("/org/freedesktop/login1", mock)
            .await
            .unwrap();
        assert!(registered);
        connection
            .request_name("org.freedesktop.login1")
            .await
            .unwrap();

        for action in [
            PowerAction::Shutdown,
            PowerAction::Restart,
            PowerAction::Suspend,
        ] {
            perform_action_on(&connection, action)
                .await
                .expect("power action succeeds");
        }
        {
            let calls = calls.lock().unwrap();
            assert_eq!(
                calls.as_slice(),
                &[
                    ("PowerOff".to_owned(), false),
                    ("Reboot".to_owned(), false),
                    ("Suspend".to_owned(), false),
                ]
            );
        }

        fail.store(true, Ordering::Relaxed);
        let error = perform_action_on(&connection, PowerAction::Restart)
            .await
            .unwrap_err();
        assert!(
            error.contains("denied by polkit rule"),
            "unexpected error: {error}"
        );

        // Other logind methods not offered by the greeter are not called by
        // this module; failures leave the connection usable for later actions.
        fail.store(false, Ordering::Relaxed);
        perform_action_on(&connection, PowerAction::Shutdown)
            .await
            .unwrap();
        assert_eq!(calls.lock().unwrap().len(), 5);
    });
}

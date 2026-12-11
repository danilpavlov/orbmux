use serde_json::{Value, json};
use std::{
    fs,
    net::{TcpListener, UdpSocket},
    path::PathBuf,
    process::{Child, Command, Output},
    sync::Mutex,
    thread::sleep,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub struct Orb {
    pub dir: PathBuf,
    pub config: PathBuf,
    child: Option<Child>,
}

pub fn port() -> u16 {
    // An orb must rebind its TCP port after a hard stop. Reserve the same
    // number on UDP across test processes, and stay below the usual ephemeral
    // TCP range so HTTP clients don't take the port while the orb is offline.
    static RESERVATIONS: Mutex<Vec<UdpSocket>> = Mutex::new(Vec::new());
    for _ in 0..128 {
        let port = 10_000 + (Uuid::new_v4().as_u128() % 20_000) as u16;
        let addr = ("127.0.0.1", port);
        if let Ok(reservation) = UdpSocket::bind(addr)
            && TcpListener::bind(addr).is_ok()
        {
            RESERVATIONS.lock().unwrap().push(reservation);
            return port;
        }
    }
    panic!("could not reserve a loopback port for the test orb");
}

impl Orb {
    pub fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("orbmux-test-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("work")).unwrap();
        let config = dir.join("orb.json");
        let address = format!("127.0.0.1:{}", port());
        let script = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/lifecycle_worker.py"
        );
        fs::write(&config, json!({
            "thread": "devbox/default", "listen": address,
            "control_token": Uuid::new_v4().to_string(),
            "peer": {"thread": "buildbox/peer", "address": address, "token": "paired-test-token"},
            "workspace": "work", "worker": ["python3", script, dir]
        }).to_string()).unwrap();
        Self {
            dir,
            config,
            child: None,
        }
    }

    pub fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_orbmux"));
        cmd.arg("-c").arg(&self.config);
        cmd
    }

    pub fn start(&mut self) {
        self.start_command(self.command());
    }

    pub fn start_command(&mut self, mut command: Command) {
        let log = self.dir.join("orb.log");
        self.child = Some(
            command
                .arg("serve")
                .stderr(fs::File::create(&log).unwrap())
                .spawn()
                .unwrap(),
        );
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(
                self.child.as_mut().unwrap().try_wait().unwrap().is_none(),
                "orb exited at startup: {}",
                fs::read_to_string(&log).unwrap()
            );
            if self
                .command()
                .arg("list-sessions")
                .output()
                .unwrap()
                .status
                .success()
            {
                break;
            }
            assert!(Instant::now() < until, "orb did not start");
            sleep(Duration::from_millis(20));
        }
    }

    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            child.wait().unwrap();
        }
    }

    pub fn run(&self, args: &[&str]) -> Value {
        let Output {
            status,
            stdout,
            stderr,
        } = self.command().args(args).output().unwrap();
        assert!(
            status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&stderr)
        );
        if stdout.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&stdout).unwrap()
        }
    }
}

impl Drop for Orb {
    fn drop(&mut self) {
        self.stop();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

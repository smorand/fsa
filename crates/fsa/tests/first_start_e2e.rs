//! SPEC-0119 program level tests: the built `fsa serve` with a scratch HOME and no variable,
//! on a free port (never 5002, never the owner's data folder). One process per case.

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_fsa");

fn free_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

/// A command with an empty environment but HOME and the extra variables.
fn command(home: &Path, vars: &[(&str, String)], args: &[String]) -> Command {
    let mut c = Command::new(BIN);
    c.arg("serve").args(args).env_clear().env("HOME", home).current_dir(home);
    for (k, v) in vars {
        c.env(k, v);
    }
    c
}

fn get(port: u16, path: &str, method: &str) -> Option<(u16, String)> {
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    let status = out.split_whitespace().nth(1)?.parse().ok()?;
    Some((status, out))
}

struct Server {
    child: Child,
    port: u16,
    out: Arc<Mutex<String>>,
}

impl Server {
    fn start(home: &Path, vars: &[(&str, String)], extra: &[&str]) -> Server {
        let port = free_port();
        let mut args = vec!["--port".to_string(), port.to_string()];
        args.extend(extra.iter().map(|s| s.to_string()));
        let mut cmd = command(home, vars, &args);
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("spawn fsa");
        let out = Arc::new(Mutex::new(String::new()));
        for stream in [
            child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
            child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
        ]
        .into_iter()
        .flatten()
        {
            let sink = out.clone();
            std::thread::spawn(move || {
                let mut s = stream;
                let mut buf = [0u8; 4096];
                while let Ok(n) = s.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    sink.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
                }
            });
        }
        Server { child, port, out }
    }

    fn wait_healthy(&mut self) {
        let start = Instant::now();
        loop {
            if let Some((200, _)) = get(self.port, "/health", "GET") {
                return;
            }
            if let Some(status) = self.child.try_wait().unwrap() {
                panic!("fsa stopped ({status}) before it served: {}", self.output());
            }
            assert!(start.elapsed() < Duration::from_secs(120), "not healthy: {}", self.output());
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn output(&self) -> String {
        self.out.lock().unwrap().clone()
    }

    /// Waits for the process to stop on its own; returns its status success flag and output.
    fn wait_exit(&mut self) -> (bool, String) {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                std::thread::sleep(Duration::from_millis(200));
                return (status.success(), self.output());
            }
            assert!(start.elapsed() < Duration::from_secs(60), "must stop: {}", self.output());
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.kill();
    }
}

fn data_dir(home: &Path) -> PathBuf {
    home.join(".local/share/fsa")
}

fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

fn last_line(text: &str) -> &str {
    text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or_default()
}

#[test]
fn e2e_0119_003_a_first_start_with_no_variable_serves_and_says_where_everything_is() {
    let home = tempfile::tempdir().unwrap();
    let mut s = Server::start(home.path(), &[], &[]);
    s.wait_healthy();
    let dir = data_dir(home.path());
    assert_eq!(mode(&dir), 0o700);
    let key = dir.join("key");
    assert_eq!(mode(&key), 0o600);
    let text = std::fs::read_to_string(&key).unwrap();
    assert_eq!(text.len(), 44);
    let (status, body) = get(s.port, "/health", "GET").unwrap();
    assert_eq!(status, 200);
    assert!(body.contains(env!("CARGO_PKG_VERSION")), "{body}");
    assert_eq!(get(s.port, "/mcp", "POST").unwrap().0, 401);
    let out = s.output();
    for line in [
        format!("data folder: {}", dir.display()),
        format!("key file: {}", key.display()),
        "setup pending: no administrator exists yet".to_string(),
    ] {
        assert!(out.lines().any(|l| l == line), "missing {line:?} in {out}");
    }
    assert!(!out.contains(&text), "the key text must not be printed");
    assert!(dir.join("admin.db").exists());
    let at = |needle: &str| out.lines().position(|l| l.starts_with(needle)).expect(needle);
    assert!(at("created the key file") < at("Serving fsa"), "{out}");
    assert!(at("Serving fsa") < at("data folder:"), "{out}");
    assert!(at("data folder:") < at("key file:"), "{out}");
    assert!(at("key file:") < at("setup pending:"), "{out}");
    assert_eq!(mode(&dir.join("fsa.lock")), 0o600);
}

#[test]
fn e2e_0119_023_a_restart_reuses_the_data_and_the_key() {
    let home = tempfile::tempdir().unwrap();
    let mut first = Server::start(home.path(), &[], &[]);
    first.wait_healthy();
    assert!(first.output().contains("created the key file"), "{}", first.output());
    first.kill();
    let key = data_dir(home.path()).join("key");
    let before = std::fs::read_to_string(&key).unwrap();
    let mut second = Server::start(home.path(), &[], &[]);
    second.wait_healthy();
    assert_eq!(std::fs::read_to_string(&key).unwrap(), before);
    assert!(!second.output().contains("created the key file"), "{}", second.output());
    assert!(data_dir(home.path()).join("admin.db").exists());
}

#[test]
fn e2e_0119_012_and_022_a_second_server_stops_and_a_killed_one_leaves_no_hold() {
    let home = tempfile::tempdir().unwrap();
    let mut first = Server::start(home.path(), &[], &[]);
    first.wait_healthy();
    let mut second = Server::start(home.path(), &[], &[]);
    let (ok, out) = second.wait_exit();
    assert!(!ok, "{out}");
    assert_eq!(
        last_line(&out),
        format!("error: another fsa is already running on {}", data_dir(home.path()).display())
    );
    assert_eq!(get(first.port, "/health", "GET").unwrap().0, 200);
    first.kill();
    let mut third = Server::start(home.path(), &[], &[]);
    third.wait_healthy();
}

#[test]
fn e2e_0119_021_a_bad_port_stops_the_start() {
    let home = tempfile::tempdir().unwrap();
    for bad in ["70000", "abc", "0"] {
        let out = command(home.path(), &[], &["--port".into(), bad.into()]).output().unwrap();
        assert!(!out.status.success(), "{bad}");
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(last_line(&err), "error: the port must be a number from 1 to 65535", "{bad}");
    }
    assert!(!data_dir(home.path()).exists(), "a refused port creates nothing");
}

#[test]
fn e2e_0119_011_without_a_home_folder_the_start_stops() {
    let mut c = Command::new(BIN);
    c.arg("serve").env_clear().current_dir(std::env::temp_dir());
    let out = c.output().unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(last_line(&err), "error: cannot find the home folder; set HOME");
}

#[test]
fn e2e_0119_025_a_database_address_replaces_only_the_database() {
    let home = tempfile::tempdir().unwrap();
    let db = home.path().join("mine.db");
    let vars = [("FSA_DATABASE_URL", format!("sqlite:{}", db.display()))];
    let mut s = Server::start(home.path(), &vars, &[]);
    s.wait_healthy();
    assert!(db.exists());
    assert!(!data_dir(home.path()).join("admin.db").exists());
    assert!(data_dir(home.path()).join("key").exists());
    assert!(s.output().lines().any(|l| l == "setup pending: no administrator exists yet"));
}

#[test]
fn e2e_0119_017_a_refused_start_prints_no_secret_and_creates_no_key() {
    let home = tempfile::tempdir().unwrap();
    let kf = home.path().join("k-open");
    std::fs::write(&kf, "hello-secret").unwrap();
    std::fs::set_permissions(&kf, std::fs::Permissions::from_mode(0o644)).unwrap();
    let vars = [("FSA_KEY_FILE", kf.display().to_string())];
    let mut s = Server::start(home.path(), &vars, &[]);
    let (ok, out) = s.wait_exit();
    assert!(!ok);
    assert_eq!(
        last_line(&out),
        format!(
            "error: the key file {p} can be read by other users; run: chmod 600 {p}",
            p = kf.display()
        )
    );
    assert!(!out.contains("hello-secret"));
    assert!(!data_dir(home.path()).join("key").exists());
    let mut names: Vec<String> = std::fs::read_dir(data_dir(home.path()))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec!["fsa.lock".to_string()],
        "a refused start leaves the folder and the hold only"
    );
}

#[test]
fn e2e_0119_012_the_order_of_refusals_port_then_home_then_hold_then_key() {
    // port before home: no HOME and a bad port
    let mut c = Command::new(BIN);
    c.args(["serve", "--port", "70000"]).env_clear().current_dir(std::env::temp_dir());
    let err = String::from_utf8_lossy(&c.output().unwrap().stderr).into_owned();
    assert_eq!(last_line(&err), "error: the port must be a number from 1 to 65535");
    // hold before key file: a server runs, the second has a bad key file too
    let home = tempfile::tempdir().unwrap();
    let mut first = Server::start(home.path(), &[], &[]);
    first.wait_healthy();
    let kf = home.path().join("k-open");
    std::fs::write(&kf, "x").unwrap();
    std::fs::set_permissions(&kf, std::fs::Permissions::from_mode(0o644)).unwrap();
    let vars = [("FSA_KEY_FILE", kf.display().to_string())];
    let mut second = Server::start(home.path(), &vars, &[]);
    let (ok, out) = second.wait_exit();
    assert!(!ok);
    assert!(last_line(&out).starts_with("error: another fsa is already running on"), "{out}");
}

/// A YAML with its own folders and a stored authentication key (what `fsa keys` writes).
fn yaml_start(home: &Path, with_key: bool, own: &str) -> PathBuf {
    let keys = home.join("keys");
    let made = Command::new(BIN)
        .args(["keys", "--dir"])
        .arg(&keys)
        .env_clear()
        .env("HOME", home)
        .output()
        .unwrap();
    assert!(made.status.success());
    let auth = if with_key {
        format!("auth:\n  jwt:\n    public_key_path: {}\n", keys.join("jwt.pub").display())
    } else {
        String::new()
    };
    let p = home.join("config.yaml");
    std::fs::write(
        &p,
        format!(
            "{auth}infra:\n  meta:\n    dir: {d}/volumes\n  blob:\n    dir: {d}/blobs\n  admin:\n    path: {d}/admin.db\n",
            d = home.join(own).display()
        ),
    )
    .unwrap();
    p
}

#[test]
fn e2e_0119_006_a_start_with_a_configuration_file_is_unchanged() {
    let home = tempfile::tempdir().unwrap();
    let cfg = yaml_start(home.path(), true, "own");
    let mut s = Server::start(home.path(), &[], &["--config", cfg.to_str().unwrap()]);
    s.wait_healthy();
    let out = s.output();
    let want = format!("on 0.0.0.0:{} (config={})", s.port, cfg.display());
    assert!(out.contains(&want), "{out}");
    assert!(!data_dir(home.path()).exists(), "no data folder: {out}");
    assert!(!out.contains("setup pending"), "{out}");
    s.kill();
    // no key in the file: the old refusal stays
    let cfg = yaml_start(home.path(), false, "empty");
    let mut t = Server::start(home.path(), &[], &["--config", cfg.to_str().unwrap()]);
    let (ok, out) = t.wait_exit();
    assert!(!ok);
    assert!(last_line(&out).starts_with("error: no auth key is configured:"), "{out}");
    // an explicit path that does not exist keeps its refusal
    let mut u = Server::start(home.path(), &[], &["--config", "/definitely/not/here.yaml"]);
    let (ok, out) = u.wait_exit();
    assert!(!ok);
    assert!(
        last_line(&out).starts_with(
            "error: ERR_INVALID_ARGUMENT: configuration file not found: /definitely/not/here.yaml"
        ),
        "{out}"
    );
    assert!(!data_dir(home.path()).exists());
}

/// The code of the `setup code: <code> open <url>/setup` line, if printed.
fn setup_code(out: &str) -> Option<String> {
    let line = out.lines().find(|l| l.starts_with("setup code: "))?;
    Some(line.split_whitespace().nth(2)?.to_string())
}

#[test]
fn e2e_0120_binary_the_setup_code_is_printed_at_start_and_changes_at_restart() {
    let home = tempfile::tempdir().unwrap();
    let mut first = Server::start(home.path(), &[], &[]);
    first.wait_healthy();
    let out = first.output();
    let code = setup_code(&out).unwrap_or_else(|| panic!("no setup code line: {out}"));
    assert_eq!(code.len(), 39, "{code}");
    assert!(out.contains("/setup"), "{out}");
    let db = std::fs::read(data_dir(home.path()).join("admin.db")).unwrap();
    assert!(!db.windows(code.len()).any(|w| w == code.as_bytes()), "code stored in clear");
    first.kill();
    let mut second = Server::start(home.path(), &[], &[]);
    second.wait_healthy();
    let again = setup_code(&second.output()).expect("a code at the restart");
    assert_ne!(again, code);
}

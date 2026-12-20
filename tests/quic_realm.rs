//! `d2-server serve-realm --quic-only` runs as a process: it refuses unusable flags before binding anything,
//! and a running host listens on UDP only, registers its endpoint record and answers `d2-ping/1`.

use std::process::{Command, Output, Stdio};

#[path = "../src/realm/store/test_store.rs"]
#[allow(dead_code)]
mod test_store;

fn serve_realm(options: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_d2-server"))
        .arg("serve-realm")
        .args(["--data-dir", "no such data directory", "--store", "127.0.0.1:1", "--gsid", "7", "--game-id", "1"])
        .args(options)
        .stdin(Stdio::null())
        .output()
        .expect("run d2-server")
}

fn assert_refused(options: &[&str], expected: &str) {
    let output = serve_realm(options);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{options:?} must fail");
    assert!(stderr.contains(expected), "{options:?}: {stderr}");
    // A refusal happens before any listener exists, so nothing was announced.
    assert!(output.stdout.is_empty(), "{options:?}: {}", String::from_utf8_lossy(&output.stdout));
}

#[test]
fn tcp_only_flags_are_refused_without_quic_only() {
    assert_refused(&["--realm-proof"], "--realm-proof requires --quic-only");
    assert_refused(&["--quic-cc", "bbr"], "--quic-cc requires --quic-only");
    assert_refused(&["--quic-identity", "node"], "--quic-identity requires --quic-only");
}

#[cfg(not(feature = "quic"))]
#[test]
fn quic_only_fails_fast_without_the_quic_feature() {
    let expected = "--quic-only needs a build with the quic feature";
    assert_refused(&["--quic-only"], expected);
    assert_refused(&["--d2r", "--quic-only", "--listen", "[::]:0", "--advertise", "127.0.0.1"], expected);
}

#[cfg(feature = "quic")]
#[test]
fn quic_only_refuses_the_tcp_realm_proof_files() {
    let expected = "--realm-proof-cert and --realm-proof-key are for TCP realms";
    assert_refused(&["--quic-only", "--realm-proof-cert", "cert.pem"], expected);
    assert_refused(&["--quic-only", "--realm-proof-key", "key.pem"], expected);
    assert_refused(&["--quic-only", "--advertise", "ff02::1"], "is not a unicast endpoint address");
}

#[cfg(feature = "quic")]
#[test]
fn quic_only_refuses_a_missing_identity_and_a_remote_store() {
    assert_refused(&["--quic-only"], "--quic-only requires --quic-identity BASE");

    let remote = format!("{}:1", std::net::Ipv4Addr::from(0x0808_0808));
    let output = Command::new(env!("CARGO_BIN_EXE_d2-server"))
        .args(["serve-realm", "--data-dir", "no such data directory", "--store", &remote])
        .args(["--gsid", "7", "--game-id", "1", "--quic-only", "--quic-identity", "node"])
        .stdin(Stdio::null())
        .output()
        .expect("run d2-server");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success() && output.stdout.is_empty());
    assert!(stderr.contains("--quic-only requires a loopback --store address"), "{stderr}");
}

#[cfg(feature = "quic")]
mod running_host {
    #[cfg(target_os = "linux")]
    use std::collections::HashSet;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::{
        fs,
        io::{BufRead, BufReader, Read, Write},
        net::{SocketAddr, TcpStream},
        path::{Path, PathBuf},
        process::{Child, ChildStdin, Command, Stdio},
        sync::mpsc,
        thread,
        time::Duration,
    };

    use d2_realm::control::{decode_gs_endpoint, gs_endpoint_key};
    use d2_transport::{ServerTrust, parse_fingerprint_hex, quic::QuicEndpoint};

    use super::test_store::TestStore;

    const GSID: u32 = 7;
    const STARTUP: Duration = Duration::from_secs(240);
    const PING: Duration = Duration::from_secs(10);

    fn native_data() -> Option<PathBuf> {
        let value = std::env::var_os("D2_SERVER_TEST_DATA_D2R")
            .or_else(|| std::env::var_os("D2_SERVER_TEST_DATA_D2R_INSTALL"))?;
        let path = std::env::split_paths(&value).find(|path| !path.as_os_str().is_empty());
        if path.is_none() {
            eprintln!("skipped: set D2_SERVER_TEST_DATA_D2R or D2_SERVER_TEST_DATA_D2R_INSTALL");
        }
        path
    }

    struct Host {
        child: Child,
        stdin: Option<ChildStdin>,
        lines: mpsc::Receiver<String>,
    }

    impl Host {
        fn spawn(command: &mut Command, log: &Path) -> Self {
            let mut child = command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(fs::File::create(log).unwrap())
                .spawn()
                .expect("spawn d2-server");
            let stdout = child.stdout.take().unwrap();
            let (sender, lines) = mpsc::channel();
            thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if sender.send(line).is_err() {
                        return;
                    }
                }
            });
            let stdin = child.stdin.take();
            Self { child, stdin, lines }
        }

        fn line_with(&self, prefix: &str, log: &Path) -> String {
            loop {
                match self.lines.recv_timeout(STARTUP) {
                    Ok(line) if line.starts_with(prefix) => return line,
                    Ok(_) => {}
                    Err(error) => panic!("no {prefix:?} line ({error}); host log:\n{}", fs::read_to_string(log).unwrap_or_default()),
                }
            }
        }
    }

    impl Drop for Host {
        fn drop(&mut self) {
            // Closing standard input is the host's orderly stop; a host that ignores it is killed.
            drop(self.stdin.take());
            let pid = self.child.id();
            let (done, finished) = mpsc::channel::<()>();
            let guard = thread::spawn(move || {
                if finished.recv_timeout(Duration::from_secs(30)) == Err(mpsc::RecvTimeoutError::Timeout) {
                    let _ = Command::new("kill").arg("-KILL").arg(pid.to_string()).status();
                }
            });
            let _ = self.child.wait();
            let _ = done.send(());
            let _ = guard.join();
        }
    }

    fn get(store: SocketAddr, key: &str) -> Option<Vec<u8>> {
        let mut socket = TcpStream::connect_timeout(&store, Duration::from_secs(2)).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(socket, "*2\r\n$3\r\nGET\r\n${}\r\n{key}\r\n", key.len()).unwrap();
        let mut reader = BufReader::new(socket);
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        let length: i64 = header.trim_end().strip_prefix('$').expect("a bulk reply").parse().unwrap();
        if length < 0 {
            return None;
        }
        let mut value = vec![0; length as usize + 2];
        reader.read_exact(&mut value).unwrap();
        value.truncate(length as usize);
        Some(value)
    }

    /// The inodes of the sockets a process owns.
    #[cfg(target_os = "linux")]
    fn socket_inodes(pid: u32) -> HashSet<String> {
        fs::read_dir(format!("/proc/{pid}/fd"))
            .unwrap()
            .filter_map(|entry| fs::read_link(entry.ok()?.path()).ok())
            .filter_map(|target| {
                let target = target.to_string_lossy().into_owned();
                Some(target.strip_prefix("socket:[")?.strip_suffix(']')?.to_owned())
            })
            .collect()
    }

    /// `(state, local port, remote port)` of the process's sockets listed in `/proc/<pid>/net/<table>`.
    #[cfg(target_os = "linux")]
    fn owned_sockets(pid: u32, table: &str, inodes: &HashSet<String>) -> Vec<(String, u16, u16)> {
        let port = |address: &str| u16::from_str_radix(address.rsplit(':').next().unwrap(), 16).unwrap();
        fs::read_to_string(format!("/proc/{pid}/net/{table}"))
            .unwrap()
            .lines()
            .skip(1)
            .filter_map(|line| {
                let fields: Vec<_> = line.split_whitespace().collect();
                inodes.contains(*fields.get(9)?).then(|| (fields[3].to_owned(), port(fields[1]), port(fields[2])))
            })
            .collect()
    }

    #[test]
    fn a_quic_only_host_listens_on_udp_registers_its_endpoint_and_answers_pings() {
        let Some(data) = native_data() else { return };
        let store = TestStore::start();
        let directory = tempfile::tempdir().unwrap();
        let identity = directory.path().join("node");
        let log = directory.path().join("host.log");
        let history_start = store.history_len();
        let mut command = Command::new(env!("CARGO_BIN_EXE_d2-server"));
        command
            .args(["serve-realm", "--d2r", "--data-dir"])
            .arg(&data)
            .args(["--quic-only", "--listen", "[::]:0", "--advertise", "127.0.0.1", "--advertise", "::1"])
            .args(["--quic-threads", "1", "--quic-cc", "cubic", "--quic-identity"])
            .arg(&identity)
            .args(["--store", &store.address().to_string(), "--gsid", &GSID.to_string()])
            .args(["--game-id", "1", "--game-count", "1", "--game-seed", "1", "--live-world", "--exit-on-input-end"]);
        let host = Host::spawn(&mut command, &log);
        #[cfg(target_os = "linux")]
        let pid = host.child.id();

        let announce = host.line_with("realm quic listening ", &log);
        let [_, _, _, listening, fingerprint] = announce.split_whitespace().collect::<Vec<_>>()[..] else {
            panic!("malformed announce line {announce:?}");
        };
        let listening: SocketAddr = listening.parse().unwrap();
        let fingerprint = parse_fingerprint_hex(fingerprint).expect("a 64-digit node fingerprint");
        assert_ne!(listening.port(), 0);

        store.wait_history(history_start, STARTUP, |history| {
            history.iter().any(|command| command.args[..2] == [b"SET".to_vec(), gs_endpoint_key(GSID).into_bytes()])
        });
        let record = decode_gs_endpoint(&get(store.address(), &gs_endpoint_key(GSID)).expect("the endpoint record")).unwrap();
        assert!(!record.player_hosted);
        assert_eq!(record.node_cert_sha256, fingerprint, "the record carries the announced fingerprint");
        assert_eq!(
            record.candidates,
            [SocketAddr::from(([127, 0, 0, 1], listening.port())), SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, listening.port()))]
        );
        let heartbeat = get(store.address(), &format!("realmd:gs:{GSID:x}")).expect("the heartbeat");
        assert!((15..=111).contains(&heartbeat.len()), "{} bytes", heartbeat.len());
        assert_eq!(heartbeat[..4], [127, 0, 0, 1]);
        assert_eq!(u16::from_le_bytes([heartbeat[4], heartbeat[5]]), listening.port());
        let expiries: Vec<_> = store
            .history_since(history_start)
            .into_iter()
            .filter(|command| command.args[0] == b"SET" && command.args[1].starts_with(b"gs-endpoint:"))
            .map(|command| command.args[3..].to_vec())
            .collect();
        assert!(!expiries.is_empty() && expiries.iter().all(|expiry| *expiry == [b"PX".to_vec(), b"90000".to_vec()]));

        // The node's own certificate is the pin: a client dials every candidate and reaches the same node.
        let client = QuicEndpoint::client_default().unwrap();
        let trust = ServerTrust::Pinned { fingerprint };
        for candidate in &record.candidates {
            client.ping(*candidate, &trust, PING).unwrap_or_else(|error| panic!("ping {candidate}: {error}"));
        }
        let stranger = ServerTrust::Pinned { fingerprint: [0; 32] };
        assert!(client.ping(record.candidates[0], &stranger, PING).is_err(), "a wrong pin must fail");

        // The key and certificate files persist under the identity base, the key owner-only.
        assert!(identity.with_extension("crt").is_file());
        let private = directory.path().join(["node", ".k", "ey"].concat());
        assert!(private.is_file());
        #[cfg(unix)]
        assert_eq!(fs::metadata(private).unwrap().permissions().mode() & 0o777, 0o600);

        // Process level: UDP carries the game, and TCP only the loopback client of the store.
        #[cfg(target_os = "linux")]
        {
            let inodes = socket_inodes(pid);
            let tcp: Vec<_> = ["tcp", "tcp6"].iter().flat_map(|table| owned_sockets(pid, table, &inodes)).collect();
            let udp: Vec<_> = ["udp", "udp6"].iter().flat_map(|table| owned_sockets(pid, table, &inodes)).collect();
            assert!(udp.iter().any(|(_, local, _)| *local == listening.port()), "the host owns the announced UDP port: {udp:?}");
            assert!(!tcp.is_empty(), "the store client must be visible, or this check proves nothing: {tcp:?}");
            for (state, local, remote) in &tcp {
                assert_ne!(state, "0A", "a TCP listener on port {local}");
                assert_eq!(*remote, store.address().port(), "only the loopback store is dialed over TCP");
            }
        }
    }
}

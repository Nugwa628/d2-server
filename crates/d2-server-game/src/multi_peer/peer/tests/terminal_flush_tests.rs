use super::*;

struct Socket<F> {
    greeted: bool,
    write: F,
}

impl<F> Read for Socket<F> {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        panic!("queued output should run before input");
    }
}

impl<F: FnMut(&[u8]) -> io::Result<usize>> Write for Socket<F> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if !self.greeted {
            self.greeted = true;
            return Ok(bytes.len());
        }
        (self.write)(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<F: FnMut(&[u8]) -> io::Result<usize>> TimedWrite for Socket<F> {
    fn set_write_timeout(&mut self, _: Duration) -> io::Result<()> {
        Ok(())
    }
}

fn run_writer(
    state: &WriterState,
    writes: Receiver<Job>,
    write: impl FnMut(&[u8]) -> io::Result<usize>,
) -> Result<(), PeerError> {
    let socket = Socket {
        greeted: false,
        write,
    };
    let mut connection = Connection::greet(socket, Compression::Raw).unwrap();
    let (input, _inputs) = mpsc::sync_channel(FRAME_INPUTS);
    run_io::<{ cfg!(windows) }>(
        &mut connection,
        writes,
        input,
        &StopHandle::default(),
        state,
        &|| 0,
        &Catalogue::default(),
        Instant::now() + ADMISSION_TIMEOUT,
    )
}

fn enqueue_flush(state: &WriterState, writer: &Sender<Job>) -> Receiver<()> {
    let (notify, receipt) = mpsc::channel();
    assert!(state.enqueue(
        writer,
        Job::new(vec![Frame::QueuedGroup(vec![0x07, 1, 2, 3, 4, 5])], Completion::Flushed {
                notifies: vec![notify],
                load_complete: false,
            }, true),
    ));
    receipt
}

fn terminal(written: Sender<()>) -> Job {
    Job::packets(
        vec![ServerMessage::GameExitSuccessful(s2c::GameExitSuccessful {})],
        Completion::Terminal {
            written,
            after_readiness: false,
            drain_quic: true,
            notifies: Vec::new(),
        },
    )
}

#[test]
fn terminal_bounds_refused_flushes_across_jobs_without_stop() {
    let mut state = WriterState::default();
    let (writer, writes) = mpsc::channel();
    let first = enqueue_flush(&state, &writer);
    let second = enqueue_flush(&state, &writer);
    for _ in 0..WRITER_JOBS {
        assert!(state.enqueue(&writer, Job::packets(Vec::new(), Completion::Ordinary)));
    }
    assert!(state.flush_deadline.get().is_none());
    let (written, ack) = mpsc::channel();
    let before = Instant::now();
    assert!(state.enqueue(&writer, terminal(written)));
    assert_eq!(state.queued.load(Ordering::Relaxed), WRITER_JOBS);
    let until = *state.flush_deadline.get().unwrap();
    assert!(until >= before + SOCKET_WRITE_TIMEOUT);
    assert!(until <= Instant::now() + SOCKET_WRITE_TIMEOUT);
    // Advance to the terminal deadline without waiting on the wall clock.
    *state.flush_deadline.get_mut().unwrap() = Instant::now();
    let mut calls = 0;
    let result = run_writer(&state, writes, |bytes| {
        calls += 1;
        match calls {
            1 => Ok(bytes.len()),
            2 => Ok(2),
            3 => {
                assert_eq!(bytes, &[2, 3, 4, 5]);
                Err(io::ErrorKind::WouldBlock.into())
            }
            _ => panic!("a refused suffix past the deadline must end the writer"),
        }
    });
    let Err(PeerError::Write(error)) = result else {
        panic!("expected a terminal flush timeout");
    };
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(calls, 3);
    assert!(state.writer_finished.load(Ordering::Acquire));
    assert!(!state.refused.load(Ordering::Acquire));
    assert_eq!(first.try_recv(), Ok(()));
    assert_eq!(second.try_recv(), Err(TryRecvError::Disconnected));
    assert_eq!(ack.try_recv(), Err(TryRecvError::Disconnected));
}

#[test]
fn gameplay_refusal_retries_only_the_unwritten_suffix() {
    let state = WriterState::default();
    let (writer, writes) = mpsc::channel();
    let receipt = enqueue_flush(&state, &writer);
    drop(writer);
    let mut calls = 0;
    run_writer(&state, writes, |bytes| {
        calls += 1;
        match calls {
            1 => Ok(2),
            2 => Err(io::ErrorKind::WouldBlock.into()),
            3 => {
                assert!(state.refused.load(Ordering::Acquire));
                assert!(state.flush_deadline.get().is_none());
                assert_eq!(receipt.try_recv(), Err(TryRecvError::Empty));
                assert_eq!(bytes, &[2, 3, 4, 5]);
                Ok(bytes.len())
            }
            _ => panic!("unexpected retry"),
        }
    })
    .unwrap();
    assert_eq!(calls, 3);
    assert_eq!(receipt.try_recv(), Ok(()));
    assert!(!state.refused.load(Ordering::Acquire));
    assert_eq!(state.backlog.load(Ordering::Relaxed), 0);
}

#[test]
fn terminal_queued_during_a_refusal_allows_recovery() {
    let state = WriterState::default();
    let (writer, writes) = mpsc::channel();
    let receipt = enqueue_flush(&state, &writer);
    let (written, ack) = mpsc::channel();
    let mut pending = Some((writer, terminal(written)));
    let mut calls = 0;
    run_writer(&state, writes, |bytes| {
        calls += 1;
        match calls {
            1 => Err(io::ErrorKind::WouldBlock.into()),
            2 => {
                assert!(state.refused.load(Ordering::Acquire));
                let (writer, job) = pending.take().unwrap();
                assert!(state.enqueue(&writer, job));
                assert!(state.flush_deadline.get().is_some());
                Ok(bytes.len())
            }
            3 => {
                assert_eq!(receipt.try_recv(), Ok(()));
                assert_eq!(ack.try_recv(), Err(TryRecvError::Empty));
                assert_eq!(bytes, &[0x06]);
                Ok(bytes.len())
            }
            _ => panic!("unexpected write after terminal"),
        }
    })
    .unwrap();
    assert_eq!(ack.try_recv(), Ok(()));
}

#[test]
fn terminal_does_not_extend_a_stop_and_close_aborts_immediately() {
    let state = WriterState::default();
    let stop = StopHandle::default();
    let start = Instant::now();
    stop.request_stop();
    assert!(!state.give_up_flush(&stop, start).unwrap());
    let (writer, _writes) = mpsc::channel();
    let (written, _ack) = mpsc::channel();
    assert!(state.enqueue(&writer, terminal(written)));
    let until = start + SOCKET_WRITE_TIMEOUT;
    assert_eq!(*state.flush_deadline.get().unwrap(), until);
    let just_before = until - Duration::from_nanos(1);
    assert!(!state.give_up_flush(&stop, just_before).unwrap());
    assert_eq!(
        state.give_up_flush(&stop, until).unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
    state.closed.store(true, Ordering::Relaxed);
    assert!(state.give_up_flush(&stop, until).unwrap());
}

#[cfg(feature = "quic")]
#[test]
fn quic_terminal_disconnect_and_leave_drain_without_drain_after_save() {
    use d2_transport::{
        ServerTrust,
        quic::{ALPN_GS, ClientEndpointConfig, Identity, QuicEndpoint, ServerEndpointConfig},
    };
    use std::io::{Read, Write};

    let identity = Identity::generate_self_signed(&["node.test".to_owned()]).unwrap();
    let config = ServerEndpointConfig::new(
        "127.0.0.1:0".parse().unwrap(),
        identity.clone(),
        vec![ALPN_GS.to_vec()],
    );
    let (server, listener) = QuicEndpoint::server(config).unwrap();
    let client_ep = QuicEndpoint::client(ClientEndpointConfig {
        bind_addr: Some("127.0.0.1:0".parse().unwrap()),
        ..Default::default()
    })
    .unwrap();
    let trust = ServerTrust::Pinned { fingerprint: identity.fingerprint() };

    for label in ["command disconnect", "watchdog disconnect", "non-stash leave"] {
        let conn = client_ep.connect(server.local_addr().unwrap(), ALPN_GS, &trust, None).unwrap();
        let mut client_stream = conn.open_bi().unwrap();
        client_stream.write_all(b"hi").unwrap();
        let (mut server_stream, _) = listener.accept().unwrap();
        let mut hello = [0; 2];
        server_stream.read_exact(&mut hello).unwrap();

        let mut connection = Connection::greet(server_stream, Compression::Raw).unwrap();
        connection.restore_session_timeouts(SOCKET_POLL).unwrap();
        let stop = StopHandle::default();
        let clock = || 0;
        let catalogue = Catalogue::default();
        let mut frames = vec![Frame::Packet(ServerMessage::Motion(ServerMotion::Terminated))];
        if label == "non-stash leave" {
            frames.push(Frame::Packet(ServerMessage::GameExitSuccessful(
                s2c::GameExitSuccessful {},
            )));
        }
        let expected_payload: Vec<u8> = frames
            .iter()
            .flat_map(|f| match f {
                Frame::Packet(p) => p.encode(),
                _ => Vec::new(),
            })
            .collect();

        let received = thread::scope(|scope| {
            let mut io = spawn(
                scope,
                connection,
                &stop,
                None,
                &clock,
                &catalogue,
                Instant::now() + ADMISSION_TIMEOUT,
            )
            .unwrap();
            assert!(!io.save_drain_armed(), "{label}: drain_after_save must remain unset");
            let ack = io.terminal(frames, false, true, Vec::new()).unwrap();
            ack.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(io.quic_drain_armed(), "{label}: QUIC terminal drain must arm");
            io.close();

            let reader = thread::spawn(move || {
                client_stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut wire = Vec::new();
                client_stream.read_to_end(&mut wire).unwrap();
                let _ = client_stream.shutdown(std::net::Shutdown::Write);
                wire
            });
            let exit = io.handler.join().unwrap();
            assert!(exit.live, "{label}: writer must exit cleanly");
            drop(exit);
            reader.join().unwrap()
        });
        assert_eq!(&received[..2], &[0xaf, 0x00], "{label}: greeting missing");
        assert!(
            received[2..].windows(expected_payload.len()).any(|w| w == expected_payload.as_slice()),
            "{label}: terminal payload missing from drained QUIC stream: {received:?}"
        );
        drop(conn);
    }
}

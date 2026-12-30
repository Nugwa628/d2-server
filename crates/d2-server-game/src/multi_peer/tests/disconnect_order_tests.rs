// SPDX-License-Identifier: AGPL-3.0-or-later

//! A player whom the server disconnects leaves the game world once, before the final save.

use super::*;
use crate::egress::{flush, frame::Client};

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Removed(Peer, LiveDeparture),
    Saved(Peer),
}

struct World {
    steps: Vec<Step>,
    requests: Vec<(Peer, u8)>,
    stash_fails: bool,
    ended: Vec<Peer>,
}

impl MultiPeerApplication for World {
    fn game_flags(&self, _: Peer) -> s2c::GameFlags {
        unreachable!()
    }

    fn load(&mut self, _: Peer) -> io::Result<ApplicationLoad> {
        unreachable!()
    }

    fn save(&mut self, peer: Peer) -> io::Result<()> {
        self.steps.push(Step::Saved(peer));
        Ok(())
    }

    fn advance(&mut self, _: u32, _: &[PeerInput]) -> io::Result<Vec<PeerReply>> {
        Ok(Vec::new())
    }

    fn stash_output(&mut self, _: Peer, final_save: bool) -> io::Result<Vec<Vec<u8>>> {
        if final_save && self.stash_fails { Err(io::Error::other("the stash waits for its receipt")) } else { Ok(Vec::new()) }
    }

    fn take_disconnect_requests(&mut self) -> Vec<(Peer, u8)> {
        std::mem::take(&mut self.requests)
    }

    fn take_ended_joiners(&mut self) -> Vec<Peer> {
        std::mem::take(&mut self.ended)
    }

    fn live_admit(
        &mut self,
        _: Peer,
        _: Client,
        _: &[ServerMessage],
        _: Option<usize>,
        _: &dyn Fn(&mut Client, &[ServerMessage], Option<usize>) -> io::Result<()>,
    ) -> Result<(), AdmitError> {
        Ok(())
    }

    fn live_remove(&mut self, peer: Peer, departure: LiveDeparture) {
        self.steps.push(Step::Removed(peer, departure));
    }

    fn live_flush(&mut self, _: Peer, _: bool, _: &mut dyn FnMut(&[u8]) -> usize) -> flush::FlushOutcome {
        flush::FlushOutcome::default()
    }
}

/// One frame with two players in the world, in which the server ends the first one's session.
fn disconnect(idle: bool, stash_fails: bool) {
    let stop = StopHandle::default();
    let catalogue = Catalogue::default();
    let started = || 0;
    thread::scope(|scope| {
        let mut game = egress_game::EgressGame::live(0);
        let mut app = World { steps: Vec::new(), requests: Vec::new(), stash_fails, ended: Vec::new() };
        let mut sessions = BTreeMap::new();
        let mut sockets = Vec::new();
        for id in [1, 2] {
            let (mut session, socket) = active_peer(scope, id, &stop, &started, &catalogue);
            game.admit(&mut app, session.peer, Client::default(), &[], None).unwrap();
            session.egress = Some(SessionEgress::Live);
            session.io.shared_stash = stash_fails;
            sessions.insert(session.peer.connection, session);
            sockets.push(socket);
        }
        let peer = sessions[&ConnectionId(1)].peer;
        let now = if idle { 24 * 60 * 60 * 1000 } else { 0 };
        if idle {
            sessions.get_mut(&ConnectionId(2)).unwrap().idle.refresh(now);
        } else {
            app.requests.push((peer, DISCONNECT_TIMED_OUT));
        }
        let mut dispatch = NormalDispatchGate::default();
        advance_frame_with(&mut sessions, &mut app, 1, &|| now, &stop, &mut dispatch, Some((&mut game, 1))).unwrap();
        if stash_fails {
            assert_eq!(app.steps, [Step::Removed(peer, LiveDeparture::Disconnected(DISCONNECT_TIMED_OUT))]);
            sessions.values_mut().for_each(|session| session.io.close());
            return;
        }
        let mut game = Some(game);
        sync_egress_game(&mut game, 1, &mut sessions, &mut app, &mut Drain::default(), &stop);
        assert_eq!(
            app.steps,
            [Step::Removed(peer, LiveDeparture::Disconnected(DISCONNECT_TIMED_OUT)), Step::Saved(peer)]
        );
        assert_eq!(game.unwrap().members(), [ConnectionId(2)]);
        assert!(sessions[&ConnectionId(2)].active());
        for session in sessions.values_mut() {
            session.io.close();
        }
    });
}

#[test]
fn a_commanded_disconnect_leaves_the_world_before_the_save() {
    disconnect(false, false);
}

#[test]
fn an_idle_player_leaves_the_world_before_the_save() {
    disconnect(true, false);
}

#[test]
fn a_player_whose_last_stash_save_fails_leaves_the_world_too() {
    disconnect(false, true);
    disconnect(true, true);
}

/// Those in the world leave through it instead.
#[test]
fn only_a_joining_player_is_closed_when_the_realm_takes_the_seat_back() {
    let stop = StopHandle::default();
    let catalogue = Catalogue::default();
    let started = || 0;
    thread::scope(|scope| {
        let mut sockets = Vec::new();
        let phases = [Phase::Joining(Instant::now() + ADMISSION_TIMEOUT), Phase::JoinParked, Phase::Active];
        let mut sessions: BTreeMap<_, _> = (1..)
            .zip(phases)
            .map(|(id, phase)| {
                let (mut session, socket) = active_peer(scope, id, &stop, &started, &catalogue);
                (session.phase, session.loaded) = (phase, false);
                sockets.push(socket);
                (session.peer.connection, session)
            })
            .collect();
        let ended = sessions.values().map(|session| session.peer).collect();
        let mut app = World { steps: Vec::new(), requests: Vec::new(), stash_fails: false, ended };
        close_ended_joiners(&mut sessions, &mut app);
        let closing: Vec<_> = sessions.values().map(|session| matches!(session.phase, Phase::Closing { .. })).collect();
        assert_eq!(closing, [true, true, false]);
        assert!(app.steps.is_empty());
        sessions.values_mut().for_each(|session| session.io.close());
    });
}

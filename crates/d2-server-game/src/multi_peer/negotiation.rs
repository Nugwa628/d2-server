//! Native negotiation runs on the pending admission worker under the logon's deadline.

use std::{
    io::{self, Read, Write},
    thread,
    time::Instant,
};

use d2_gs::d2r::{CAP_MOD_PROTOCOL, ModHandshake, ModManifest, Profile, negotiate_server_with_mods};
use d2_transport::PeerStream;

use crate::{host::StopHandle, session::SOCKET_POLL};

/// The active mods, plus wide unit states and tall bags for extended data, and missile outcomes when mod protocol is enabled.
pub(super) fn offered_manifest(profile: Profile) -> ModManifest {
    let mut manifest = crate::mods::active_mod_manifest();
    if profile.data_profile().is_extended() {
        manifest = manifest.offering_wide_states().offering_bag_rows();
    }
    if profile.supports(CAP_MOD_PROTOCOL) {
        manifest = manifest.offering_missile_outcomes();
    }
    manifest
}

pub(super) fn negotiate(
    socket: &mut PeerStream,
    profile: Profile,
    stop: &StopHandle,
    deadline: Instant,
) -> io::Result<ModHandshake> {
    // Blocking receive timeouts can invalidate a Windows socket. Admission switches back
    // to blocking mode before greeting. No buffered reader may consume the pipelined logon.
    socket.set_nonblocking(true)?;
    let mut stream = AdmissionSocket {
        socket,
        stop,
        deadline,
    };
    negotiate_server_with_mods(&mut stream, profile, &offered_manifest(profile))
}

struct AdmissionSocket<'a> {
    socket: &'a mut PeerStream,
    stop: &'a StopHandle,
    deadline: Instant,
}

impl AdmissionSocket<'_> {
    fn poll(
        &mut self,
        mut transfer: impl FnMut(&mut PeerStream) -> io::Result<usize>,
    ) -> io::Result<usize> {
        loop {
            if self.stop.is_requested() {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match transfer(self.socket) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(SOCKET_POLL.min(remaining));
                }
                result => return result,
            }
        }
    }
}

impl Read for AdmissionSocket<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.poll(|socket| socket.read(buf))
    }
}

impl Write for AdmissionSocket<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.poll(|socket| socket.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

#[cfg(test)]
mod tests {
    use d2_gs::d2r::{ALL_CAPABILITIES, EXTENDED_CAPABILITIES, REQUIRED_CAPABILITIES};

    use super::*;

    #[test]
    fn offered_manifest_adds_core_entries_for_matching_profiles() {
        let mods = crate::mods::active_mod_manifest();
        assert_eq!(offered_manifest(Profile::new(1, REQUIRED_CAPABILITIES)), mods);
        assert_eq!(
            offered_manifest(Profile::new(1, ALL_CAPABILITIES)),
            mods.clone().offering_missile_outcomes()
        );
        assert_eq!(
            offered_manifest(Profile::new(1, EXTENDED_CAPABILITIES)),
            mods.offering_wide_states().offering_bag_rows().offering_missile_outcomes()
        );
    }
}

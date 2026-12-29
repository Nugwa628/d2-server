//! Native negotiation runs on the pending admission worker under the logon's deadline.

use std::{
    io::{self, Read, Write},
    thread,
    time::Instant,
};

use d2_gs::d2r::{ModHandshake, ModManifest, Profile, negotiate_server_with_mods};
use d2_transport::PeerStream;

use crate::{host::StopHandle, session::SOCKET_POLL};

/// The active mods, plus wide unit states and tall bags for the data profile whose tables can hold them.
pub(super) fn offered_manifest(profile: Profile) -> ModManifest {
    let manifest = crate::mods::active_mod_manifest();
    if profile.data_profile().is_extended() { manifest.offering_wide_states().offering_bag_rows() } else { manifest }
}

/// What a 1.14d seat is offered of the same manifest, from the mod channels its ticket grants. `Err` names the package
/// without which it cannot play.
#[cfg(feature = "quic")]
pub(super) fn classic_manifest(profile: Profile, limits: d2_tickets::SeatCapabilities) -> Result<ModManifest, String> {
    filter_classic(offered_manifest(profile), &crate::mods::active_mod_builtins(), limits)
}

#[cfg(feature = "quic")]
fn filter_classic(
    mut manifest: ModManifest,
    builtins: &std::collections::BTreeMap<String, String>,
    limits: d2_tickets::SeatCapabilities,
) -> Result<ModManifest, String> {
    use d2_gs::d2r::{BAG_ROWS, WIDE_STATES};

    let mut missing = None;
    manifest.mods.retain(|entry| {
        let builtin = builtins.get(&entry.mod_id).map(String::as_str);
        let offered = match (entry.mod_id.as_str(), builtin) {
            (BAG_ROWS, _) => return false,
            (WIDE_STATES, _) => return limits.allows_channel(WIDE_STATES),
            (_, Some(builtin)) => limits.allows_channel(builtin),
            (_, None) => return entry.required,
        };
        // Without the page mod's channel the client could neither show nor keep page 6.
        if !offered && (entry.required || builtin == Some(crate::builtins::player_pages::PLAYER_PAGES_NAME)) {
            missing.get_or_insert_with(|| entry.mod_id.clone());
        }
        offered
    });
    missing.map_or(Ok(manifest), Err)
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
    use d2_gs::d2r::{ALL_CAPABILITIES, EXTENDED_CAPABILITIES};

    use super::*;

    #[test]
    fn only_the_extended_data_profile_offers_wide_states_and_bag_rows() {
        let mods = crate::mods::active_mod_manifest();
        assert_eq!(offered_manifest(Profile::new(1, ALL_CAPABILITIES)), mods, "plain data: the manifest is unchanged");
        assert_eq!(offered_manifest(Profile::new(1, EXTENDED_CAPABILITIES)), mods.offering_wide_states().offering_bag_rows());
    }
}

#[cfg(all(test, feature = "quic"))]
mod classic_tests {
    use d2_gs::d2r::{BAG_ROWS, ModManifest, ModManifestEntry, WIDE_STATES};
    use d2_tickets::{SEAT_CAP_CLASSIC_114D, SEAT_CHANNELS, SEAT_CHANNELS_KNOWN, SeatCapabilities, seat_channel_bit};

    use super::filter_classic;
    use crate::builtins::player_pages::PLAYER_PAGES_NAME;

    /// The mod ids left for a seat with the channels of `granted`; each entry is a mod id, its built-in and `required`.
    fn left(mods: &[(&str, Option<&str>, bool)], granted: u32) -> Result<Vec<String>, String> {
        let manifest = ModManifest {
            mods: mods
                .iter()
                .zip(1u16..)
                .map(|(&(id, _, required), channel_id)| ModManifestEntry {
                    channel_id,
                    mod_id: id.into(),
                    min_version: "1.0.0".into(),
                    required,
                })
                .collect(),
        };
        let builtins = mods.iter().filter_map(|&(id, builtin, _)| Some((id.into(), builtin?.into()))).collect();
        let limits = SeatCapabilities { flags: SEAT_CAP_CLASSIC_114D, mod_channels: granted };
        filter_classic(manifest, &builtins, limits).map(|manifest| manifest.mods.into_iter().map(|entry| entry.mod_id).collect())
    }

    #[test]
    fn a_seat_is_offered_only_the_channels_of_its_ticket() {
        let pages = seat_channel_bit(PLAYER_PAGES_NAME).unwrap();
        for name in SEAT_CHANNELS.into_iter().filter(|name| *name != PLAYER_PAGES_NAME && *name != WIDE_STATES) {
            let mods = [("some-mod", Some(name), false)];
            assert_eq!(left(&mods, seat_channel_bit(name).unwrap()).unwrap(), ["some-mod"], "{name}");
            assert!(left(&mods, SEAT_CHANNELS_KNOWN & !seat_channel_bit(name).unwrap()).unwrap().is_empty(), "{name}");
            // What the realm requires of everybody cannot be left out: no seat then.
            let required = [("some-mod", Some(name), true)];
            assert_eq!(left(&required, 0), Err("some-mod".into()), "{name}");
        }
        assert_eq!(left(&[("pages-mod", Some(PLAYER_PAGES_NAME), false)], pages).unwrap(), ["pages-mod"]);
        // Without that channel the client would lose sight of page 6.
        assert_eq!(left(&[("pages-mod", Some(PLAYER_PAGES_NAME), false)], SEAT_CHANNELS_KNOWN & !pages), Err("pages-mod".into()));
        assert_eq!(left(&[(WIDE_STATES, None, false)], seat_channel_bit(WIDE_STATES).unwrap()).unwrap(), [WIDE_STATES]);
        assert!(left(&[(WIDE_STATES, None, false)], 0).unwrap().is_empty());
    }

    #[test]
    fn no_grant_brings_the_developer_menu_or_the_bag_rows() {
        let menu = crate::builtins::dev_menu::DEV_MENU_NAME;
        assert_eq!(left(&[("menu", Some(menu), false), (BAG_ROWS, None, true)], u32::MAX).unwrap(), Vec::<String>::new());
        assert_eq!(left(&[("menu", Some(menu), true)], u32::MAX), Err("menu".into()));
        // Plain data is named only when everybody must have it.
        let data = [("data", None, true), ("cosmetic", None, false)];
        assert_eq!(left(&data, 0).unwrap(), ["data"]);
    }
}

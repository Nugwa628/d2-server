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

/// What a 1.14d seat is offered of the same manifest, from the mod channels its ticket grants. `Err` names the package
/// without which it cannot play, and which its ticket does not grant.
#[cfg(feature = "quic")]
pub(super) fn classic_manifest(profile: Profile, limits: d2_tickets::SeatCapabilities) -> Result<ModManifest, String> {
    filter_classic(offered_manifest(profile), &crate::mods::active_mod_builtins(), limits)
}

/// What a Classic single-player seat is offered: excludes D2R-only channels (`dev-menu`,
/// `combat-telemetry`, `bag_rows`, `missile_outcomes`) while keeping Classic-supported channels.
pub fn classic_sp_manifest(profile: Profile) -> ModManifest {
    use d2_gs::d2r::{BAG_ROWS, MISSILE_OUTCOMES};

    let mut manifest = offered_manifest(profile);
    let builtins = crate::mods::active_mod_builtins();
    manifest.mods.retain(|entry| {
        if matches!(entry.mod_id.as_str(), BAG_ROWS | MISSILE_OUTCOMES) {
            return false;
        }
        match builtins.get(&entry.mod_id).map(String::as_str) {
            Some(
                crate::builtins::dev_menu::DEV_MENU_NAME
                | crate::builtins::combat_telemetry::COMBAT_TELEMETRY_NAME,
            ) => false,
            _ => true,
        }
    });
    manifest
}

/// A 1.14d seat joins without these even where required; a grant still offers them (`dev-menu`: `SEAT_CHANNELS` bit 7).
#[cfg(feature = "quic")]
const D2R_ONLY: [&str; 6] = [
    crate::builtins::stash_send::STASH_SEND_NAME,
    crate::builtins::stash_tabs::STASH_TABS_NAME,
    crate::builtins::vendor_refresh::VENDOR_REFRESH_NAME,
    crate::builtins::belt_refill::BELT_REFILL_NAME,
    crate::builtins::combat_telemetry::COMBAT_TELEMETRY_NAME,
    crate::builtins::dev_menu::DEV_MENU_NAME,
];

#[cfg(feature = "quic")]
fn filter_classic(
    mut manifest: ModManifest,
    builtins: &std::collections::BTreeMap<String, String>,
    limits: d2_tickets::SeatCapabilities,
) -> Result<ModManifest, String> {
    use d2_gs::d2r::{BAG_ROWS, MISSILE_OUTCOMES, WIDE_STATES};

    let mut missing = None;
    manifest.mods.retain(|entry| {
        let builtin = builtins.get(&entry.mod_id).map(String::as_str);
        let offered = match (entry.mod_id.as_str(), builtin) {
            (BAG_ROWS | MISSILE_OUTCOMES, _) => return false,
            (WIDE_STATES, _) => return limits.allows_channel(WIDE_STATES),
            (_, Some(builtin)) => limits.allows_channel(builtin),
            (_, None) => return entry.required,
        };
        // Without the page mod's channel the client could neither show nor keep page 6.
        let needed = match builtin {
            Some(crate::builtins::player_pages::PLAYER_PAGES_NAME) => true,
            Some(name) if D2R_ONLY.contains(&name) => false,
            _ => entry.required,
        };
        if !offered && needed {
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
    negotiate_with_manifest(socket, profile, &offered_manifest(profile), stop, deadline)
}

pub(super) fn negotiate_with_manifest(
    socket: &mut PeerStream,
    profile: Profile,
    manifest: &ModManifest,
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
    negotiate_server_with_mods(&mut stream, profile, manifest)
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

#[cfg(all(test, feature = "quic"))]
mod classic_tests {
    use d2_gs::d2r::{BAG_ROWS, ModManifest, ModManifestEntry, WIDE_STATES};
    use d2_tickets::{SEAT_CAP_CLASSIC_114D, SEAT_CHANNELS, SEAT_CHANNELS_KNOWN, SeatCapabilities, seat_channel_bit};

    use super::filter_classic;
    use crate::builtins::{dev_menu::DEV_MENU_NAME, player_pages::PLAYER_PAGES_NAME};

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
            // These are for the D2R client alone: a realm that requires them of it still takes a 1.14d seat.
            let required = [("some-mod", Some(name), true)];
            assert!(left(&required, 0).unwrap().is_empty(), "{name}");
        }
        assert_eq!(left(&[("pages-mod", Some(PLAYER_PAGES_NAME), false)], pages).unwrap(), ["pages-mod"]);
        // Without that channel the client would lose sight of page 6.
        assert_eq!(left(&[("pages-mod", Some(PLAYER_PAGES_NAME), false)], SEAT_CHANNELS_KNOWN & !pages), Err("pages-mod".into()));
        assert_eq!(left(&[(WIDE_STATES, None, false)], seat_channel_bit(WIDE_STATES).unwrap()).unwrap(), [WIDE_STATES]);
        assert!(left(&[(WIDE_STATES, None, false)], 0).unwrap().is_empty());
    }

    #[test]
    fn only_a_d2r_seat_is_offered_missile_outcomes() {
        use d2_gs::d2r::{EXTENDED_CAPABILITIES, MISSILE_OUTCOMES, MISSILE_OUTCOMES_CHANNEL, Profile};

        let profile = Profile::new(1, EXTENDED_CAPABILITIES);
        assert!(super::offered_manifest(profile).offers_missile_outcomes(), "a D2R seat");
        for granted in [0, classic_client(), SEAT_CHANNELS_KNOWN, u32::MAX] {
            let limits = SeatCapabilities { flags: SEAT_CAP_CLASSIC_114D, mod_channels: granted };
            let offer = super::classic_manifest(profile, limits).unwrap();
            assert!(offer.mods.iter().all(|entry| entry.mod_id != MISSILE_OUTCOMES && entry.channel_id != MISSILE_OUTCOMES_CHANNEL));
            // A 1.14d client must answer every entry it is offered, so not even a required one may reach it.
            assert!(left(&[(MISSILE_OUTCOMES, None, true)], granted).unwrap().is_empty(), "{granted:#x}");
        }
    }

    #[test]
    fn only_a_granted_seat_is_offered_the_developer_menu() {
        let bit = seat_channel_bit(DEV_MENU_NAME).unwrap();
        for required in [false, true] {
            let menu = [("menu", Some(DEV_MENU_NAME), required)];
            assert_eq!(left(&menu, bit).unwrap(), ["menu"], "required = {required}");
            assert!(left(&menu, SEAT_CHANNELS_KNOWN & !bit).unwrap().is_empty(), "required = {required}");
        }
    }

    #[test]
    fn no_grant_brings_the_bag_rows() {
        assert!(left(&[(BAG_ROWS, None, true)], u32::MAX).unwrap().is_empty());
        // Plain data is named only when everybody must have it.
        let data = [("data", None, true), ("cosmetic", None, false)];
        assert_eq!(left(&data, 0).unwrap(), ["data"]);
    }

    /// The packages of the live Median XL realm (all 8 server mods, including `dev-menu` which defaults to `required = true`).
    const MEDIAN_XL: [(&str, Option<&str>, bool); 9] = [
        ("data", None, true),
        ("pages", Some("player-pages"), true),
        ("send", Some("stash-send"), true),
        ("tabs", Some("stash-tabs"), true),
        ("vendor", Some("vendor-refresh"), true),
        ("belt", Some("belt-refill"), true),
        ("telemetry", Some("combat-telemetry"), true),
        ("dev-menu", Some("dev-menu"), true),
        (WIDE_STATES, None, false),
    ];

    fn classic_client() -> u32 {
        seat_channel_bit(WIDE_STATES).unwrap() | seat_channel_bit(PLAYER_PAGES_NAME).unwrap()
    }

    #[test]
    fn the_median_xl_realm_takes_a_seat_with_only_wide_states_and_pages() {
        assert_eq!(left(&MEDIAN_XL, classic_client()).unwrap(), ["data", "pages", WIDE_STATES]);
    }

    #[test]
    fn the_median_xl_realm_offers_the_developer_menu_to_a_granted_seat_only() {
        let bit = seat_channel_bit(DEV_MENU_NAME).unwrap();
        assert_eq!(left(&MEDIAN_XL, classic_client() | bit).unwrap(), ["data", "pages", "dev-menu", WIDE_STATES]);
        // Ungranted, the required package is left out instead of refusing the seat.
        let offered = left(&MEDIAN_XL, SEAT_CHANNELS_KNOWN & !bit).unwrap();
        assert!(offered.iter().all(|id| id != "dev-menu"), "{offered:?}");
        assert!(offered.iter().any(|id| id == "pages"), "{offered:?}");
    }

    #[test]
    fn what_a_seat_cannot_do_without_still_refuses_it() {
        let wide = seat_channel_bit(WIDE_STATES).unwrap();
        assert_eq!(left(&MEDIAN_XL, wide), Err("pages".into()));
        for name in ["ragdoll-physics", "not-known-yet"] {
            let mods = [&MEDIAN_XL[..], &[("extra", Some(name), true)]].concat();
            for granted in [classic_client(), u32::MAX] {
                assert_eq!(left(&mods, granted), Err("extra".into()), "{name}");
            }
        }
    }
}

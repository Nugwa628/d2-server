// SPDX-License-Identifier: AGPL-3.0-or-later
//! What a seat of the 1.14d client may not do.
//!
//! The commands of such a seat are untrusted. Most handlers check a claim against the world on their own; the ones
//! here do not, or reach something the 1.14d client does not have.

use d2_gs::movement::MoveCommand;

use super::LiveWorld;
use crate::{
    egress::frame::Game,
    quest::qs,
};

const UNIT_MONSTER: u32 = 1;
const UNIT_OBJECT: u8 = 2;
/// The last area the 1.14d client has.
const LAST_CLASSIC_AREA: i32 = 136;
/// Objects with a panel for an item (0x44): the Horadric Orifice and the obelisks.
const PANEL_CLASSES: [i32; 3] = [0x98, 0x50, 0x5a];
const CLASS_AKARA: i32 = 0x94;
/// How far from itself an NPC may be sent, in subtiles.
const NPC_WALK_RANGE: i64 = 50;
/// The NPC of a text the player reads in the quest journal.
const JOURNAL_NPC: u32 = u32::MAX;
/// A position the client reports counts at most this far from the server's position, once in this many frames.
const POSITION_CLAIM_RANGE: i32 = 45;
const POSITION_CLAIM_FRAMES: u32 = 25;

/// The position reports of one seat.
#[derive(Debug, Clone, Default)]
pub struct PositionClaims {
    last: Option<u32>,
    refused: u32,
}

/// Whether `level` is an area the client of this player does not have.
pub(crate) fn area_missing(game: &Game, index: usize, level: i32) -> bool {
    level > LAST_CLASSIC_AREA && game.clients.get(index).is_some_and(|client| client.classic)
}

impl LiveWorld {
    /// Whether the command of a 1.14d seat is dropped.
    pub(super) fn classic_refuses(&mut self, index: usize, packet: &[u8]) -> bool {
        if !self.game.clients[index].classic {
            return false;
        }
        let word = |at: usize| packet.get(at..at + 4).map(|bytes| u32::from_le_bytes(bytes.try_into().expect("four bytes")));
        let talking = |npc: Option<u32>| {
            npc.is_some_and(|npc| self.area.quests().is_some_and(|quests| quests.npc_session_state(npc, index).is_some()))
        };
        match packet[0] {
            0x31 => word(1) != Some(JOURNAL_NPC) && !talking(word(1)),
            // The client closes the dialogue before it asks Akara to give the points back.
            0x38 => !talking(word(5)) && !(word(1) == Some(0) && self.is_akara(word(5))),
            // The handler takes any object: it eats the item in hand and starts or resets the object.
            0x44 => {
                let world = &self.act_slot(self.client_act(index)).world;
                let asked = word(5).filter(|&guid| self.interaction_target(index) == Some((UNIT_OBJECT, guid)));
                !asked.and_then(|guid| world.object(guid)).is_some_and(|object| PANEL_CLASSES.contains(&object.class))
            }
            0x58 if packet.len() == 3 => !self.quest_finished(index, packet[1]) || packet[2] != 0,
            // X stands before Y; the handler names them the other way round.
            0x59 => !self.npc_walk_in_range(word(1), word(5), word(9), word(13)),
            0x5F => self.position_claim_refused(index, packet),
            _ => false,
        }
    }

    fn is_akara(&self, npc: Option<u32>) -> bool {
        self.area.st.units.iter().any(|unit| unit.kind == UNIT_MONSTER && Some(unit.guid) == npc && unit.class_id == CLASS_AKARA)
    }

    fn quest_finished(&self, index: usize, quest: u8) -> bool {
        self.area.quests().is_some_and(|quests| {
            usize::from(quest) < 48
                && quests.player_by_client(index).is_some_and(|player| {
                    [qs::COMPLETED, qs::REWARD_AWAITS, qs::JUST_COMPLETED, qs::FINISHED_PREVIOUS]
                        .into_iter()
                        .any(|state| quests.qget(player, quest, state))
                })
        })
    }

    fn npc_walk_in_range(&self, kind: Option<u32>, guid: Option<u32>, x: Option<u32>, y: Option<u32>) -> bool {
        let (Some(UNIT_MONSTER), Some(guid), Some(x), Some(y)) = (kind, guid, x, y) else { return false };
        self.area.st.units.iter().find(|unit| unit.kind == UNIT_MONSTER && unit.guid == guid).is_some_and(|npc| {
            let far = |at: u32, from: i32| (i64::from(at) - i64::from(from)).abs() > NPC_WALK_RANGE;
            !far(x, npc.pos.0) && !far(y, npc.pos.1)
        })
    }

    fn position_claim_refused(&mut self, index: usize, packet: &[u8]) -> bool {
        let Some(MoveCommand::UpdatePlayerPos(claim)) = MoveCommand::decode(packet) else { return true };
        let Some(at) = self.slots[index].as_ref().map(|slot| slot.walker.path.subtile()) else { return true };
        let distance = |a: u16, b: u16| (i32::from(a) - i32::from(b)).abs();
        let far = distance(claim.x, at[0]).max(distance(claim.y, at[1]));
        let frame = self.game.frame;
        let claims = &mut self.game.clients[index].position_claims;
        let early = claims.last.is_some_and(|last| frame.wrapping_sub(last) < POSITION_CLAIM_FRAMES);
        if far <= POSITION_CLAIM_RANGE && !early {
            claims.last = Some(frame);
            return false;
        }
        claims.refused = claims.refused.saturating_add(1);
        // The first one can be lag; many are not.
        if matches!(claims.refused, 1 | 10 | 100 | 1000) {
            eprintln!("live world: client {index} reported a position {far} subtiles off, refused {} so far", claims.refused);
        }
        true
    }
}

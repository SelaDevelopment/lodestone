use anyhow::{Result, bail};
use serde::Deserialize;
use std::collections::HashMap;

include!(concat!(env!("OUT_DIR"), "/versions.rs"));

type Packets = HashMap<String, HashMap<String, HashMap<String, i32>>>;

#[derive(Deserialize)]
struct Raw {
    id: String,
    protocol: i32,
    packets: Packets,
    blocks: Vec<(u8, u32)>,
    player_entity: i32,
}

/// Clientbound packets the bot reacts to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cb {
    Other,
    LoginDisconnect,
    Hello,
    LoginFinished,
    Compression,
    CustomQuery,
    CookieRequest,
    Disconnect,
    FinishConfiguration,
    KeepAlive,
    Ping,
    ResourcePackPush,
    Transfer,
    SelectKnownPacks,
    CodeOfConduct,
    AddEntity,
    BlockUpdate,
    ChunkBatchStart,
    ChunkBatchFinished,
    DisguisedChat,
    EntityPositionSync,
    ForgetLevelChunk,
    LevelChunk,
    Login,
    MoveEntityPos,
    MoveEntityPosRot,
    PongResponse,
    PlayerChat,
    PlayerCombatKill,
    PlayerInfoRemove,
    PlayerInfoUpdate,
    PlayerPosition,
    RemoveEntities,
    Respawn,
    SectionBlocksUpdate,
    SetEntityMotion,
    SetHealth,
    SetTime,
    StartConfiguration,
    SystemChat,
    TeleportEntity,
}

/// Names a version lacks are skipped, so renamed packets list both names.
const LOGIN_CB: &[(&str, Cb)] = &[
    ("login_disconnect", Cb::LoginDisconnect),
    ("hello", Cb::Hello),
    // Name of hello since 26.4.
    ("key", Cb::Hello),
    ("login_finished", Cb::LoginFinished),
    ("login_compression", Cb::Compression),
    // Name of login_compression since 26.4.
    ("setup_compression", Cb::Compression),
    ("custom_query", Cb::CustomQuery),
    ("cookie_request", Cb::CookieRequest),
];

const COMMON_CB: &[(&str, Cb)] = &[
    ("cookie_request", Cb::CookieRequest),
    ("disconnect", Cb::Disconnect),
    ("keep_alive", Cb::KeepAlive),
    ("ping", Cb::Ping),
    ("resource_pack_push", Cb::ResourcePackPush),
    ("transfer", Cb::Transfer),
];

const CONFIG_CB: &[(&str, Cb)] = &[
    ("finish_configuration", Cb::FinishConfiguration),
    ("select_known_packs", Cb::SelectKnownPacks),
    ("code_of_conduct", Cb::CodeOfConduct),
];

const PLAY_CB: &[(&str, Cb)] = &[
    ("add_entity", Cb::AddEntity),
    ("block_update", Cb::BlockUpdate),
    ("chunk_batch_start", Cb::ChunkBatchStart),
    ("chunk_batch_finished", Cb::ChunkBatchFinished),
    ("disguised_chat", Cb::DisguisedChat),
    ("entity_position_sync", Cb::EntityPositionSync),
    ("forget_level_chunk", Cb::ForgetLevelChunk),
    ("level_chunk_with_light", Cb::LevelChunk),
    ("login", Cb::Login),
    ("move_entity_pos", Cb::MoveEntityPos),
    ("move_entity_pos_rot", Cb::MoveEntityPosRot),
    ("pong_response", Cb::PongResponse),
    ("player_chat", Cb::PlayerChat),
    ("player_combat_kill", Cb::PlayerCombatKill),
    ("player_info_remove", Cb::PlayerInfoRemove),
    ("player_info_update", Cb::PlayerInfoUpdate),
    ("player_position", Cb::PlayerPosition),
    ("remove_entities", Cb::RemoveEntities),
    ("respawn", Cb::Respawn),
    ("section_blocks_update", Cb::SectionBlocksUpdate),
    ("set_entity_motion", Cb::SetEntityMotion),
    ("set_health", Cb::SetHealth),
    ("set_time", Cb::SetTime),
    ("start_configuration", Cb::StartConfiguration),
    ("system_chat", Cb::SystemChat),
    ("teleport_entity", Cb::TeleportEntity),
];

macro_rules! serverbound {
    ($($field:ident = $state:literal $name:literal;)*) => {
        /// Serverbound packet ids, or minus one when the version lacks the packet.
        pub struct Sb { $(pub $field: i32,)* }

        fn serverbound(p: &Packets) -> Sb {
            Sb { $($field: lookup(p, $state, "serverbound", $name),)* }
        }
    };
}

serverbound! {
    login_hello = "login" "hello";
    custom_query_answer = "login" "custom_query_answer";
    login_acknowledged = "login" "login_acknowledged";
    login_cookie_response = "login" "cookie_response";
    config_client_information = "configuration" "client_information";
    config_cookie_response = "configuration" "cookie_response";
    config_custom_payload = "configuration" "custom_payload";
    config_finish = "configuration" "finish_configuration";
    config_keep_alive = "configuration" "keep_alive";
    config_pong = "configuration" "pong";
    config_resource_pack = "configuration" "resource_pack";
    config_known_packs = "configuration" "select_known_packs";
    accept_code_of_conduct = "configuration" "accept_code_of_conduct";
    accept_teleportation = "play" "accept_teleportation";
    chat_command = "play" "chat_command";
    chat = "play" "chat";
    chunk_batch_received = "play" "chunk_batch_received";
    client_command = "play" "client_command";
    client_tick_end = "play" "client_tick_end";
    configuration_acknowledged = "play" "configuration_acknowledged";
    cookie_response = "play" "cookie_response";
    keep_alive = "play" "keep_alive";
    move_pos = "play" "move_player_pos";
    move_pos_rot = "play" "move_player_pos_rot";
    move_rot = "play" "move_player_rot";
    move_status = "play" "move_player_status_only";
    ping_request = "play" "ping_request";
    player_command = "play" "player_command";
    player_input = "play" "player_input";
    player_loaded = "play" "player_loaded";
    pong = "play" "pong";
    resource_pack = "play" "resource_pack";
}

fn lookup(p: &Packets, state: &str, dir: &str, name: &str) -> i32 {
    p.get(state)
        .and_then(|s| s.get(dir))
        .and_then(|d| d.get(name))
        .copied()
        .unwrap_or(-1)
}

/// Wire format differences between versions.
pub struct Format {
    /// Chunk sections carry a fluid count. Since 26.1.
    pub fluid_count: bool,
    /// Entity moves carry a step count and syncs a path type. Since 26.3.
    pub stepped_moves: bool,
    /// Teleport accepts echo the position. Since 26.3.
    pub teleport_echo: bool,
    /// Compression starts after login_acknowledged, when login_finished
    /// asks for it, instead of right after the threshold packet. Since 26.4.
    pub late_compression: bool,
    /// Chunk sections carry a biome per block instead of per 4x4x4 cell. Since 26.4.
    pub block_biomes: bool,
}

/// Everything that changes between supported versions.
pub struct Version {
    pub id: String,
    pub protocol: i32,
    pub sb: Sb,
    pub fmt: Format,
    login: Vec<Cb>,
    config: Vec<Cb>,
    play: Vec<Cb>,
    classes: Vec<u8>,
    pub player_entity: i32,
}

fn table(p: &Packets, state: &str, lists: &[&[(&str, Cb)]]) -> Vec<Cb> {
    let mut t = vec![Cb::Other; 256];
    for list in lists {
        for (name, cb) in *list {
            let id = lookup(p, state, "clientbound", name);
            if (0..256).contains(&id) {
                t[id as usize] = *cb;
            }
        }
    }
    t
}

impl Version {
    fn parse(json: &str) -> Result<Self> {
        let r: Raw = serde_json::from_str(json)?;
        let mut classes = Vec::new();
        for (c, n) in &r.blocks {
            classes.extend(std::iter::repeat_n(*c, *n as usize));
        }
        Ok(Self {
            id: r.id,
            protocol: r.protocol,
            sb: serverbound(&r.packets),
            fmt: Format {
                fluid_count: r.protocol >= 775,
                stepped_moves: r.protocol >= 777,
                teleport_echo: r.protocol >= 777,
                late_compression: r.protocol >= 778,
                block_biomes: r.protocol >= 778,
            },
            login: table(&r.packets, "login", &[LOGIN_CB]),
            config: table(&r.packets, "configuration", &[COMMON_CB, CONFIG_CB]),
            play: table(&r.packets, "play", &[COMMON_CB, PLAY_CB]),
            classes,
            player_entity: r.player_entity,
        })
    }

    pub fn login_cb(&self, id: i32) -> Cb {
        self.login.get(id as usize).copied().unwrap_or(Cb::Other)
    }

    pub fn config_cb(&self, id: i32) -> Cb {
        self.config.get(id as usize).copied().unwrap_or(Cb::Other)
    }

    pub fn play_cb(&self, id: i32) -> Cb {
        self.play.get(id as usize).copied().unwrap_or(Cb::Other)
    }

    /// Collision class of a block state.
    pub fn class(&self, state: i32) -> u8 {
        self.classes
            .get(state as usize)
            .copied()
            .unwrap_or(crate::world::class::FULL)
    }
}

/// All embedded versions, oldest first.
pub fn all() -> Result<Vec<Version>> {
    let mut v = EMBEDDED
        .iter()
        .map(|j| Version::parse(j))
        .collect::<Result<Vec<_>>>()?;
    let key = |v: &Version| {
        v.id.split('.')
            .map(|p| p.parse().unwrap_or(0))
            .collect::<Vec<u32>>()
    };
    v.sort_by_key(key);
    Ok(v)
}

/// Picks a version by name, or by protocol when name is auto.
pub fn pick(name: &str, protocol: Option<i32>) -> Result<Version> {
    let all = all()?;
    let list = all
        .iter()
        .map(|v| v.id.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let found = if name == "auto" {
        all.into_iter().rfind(|v| Some(v.protocol) == protocol)
    } else {
        all.into_iter().find(|v| v.id == name)
    };
    match found {
        Some(v) => Ok(v),
        None if name == "auto" => bail!(
            "server protocol {} is not supported, supported versions are {list}",
            protocol.unwrap_or(-1)
        ),
        None => bail!("unknown version {name}, supported versions are {list}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_versions_parse() {
        let all = all().unwrap();
        assert!(!all.is_empty());
        for v in &all {
            assert!(v.sb.keep_alive >= 0, "{}", v.id);
            assert!(v.sb.move_pos_rot >= 0, "{}", v.id);
            assert_eq!(v.class(0), crate::world::class::AIR);
            assert!(v.play.contains(&Cb::LevelChunk), "{}", v.id);
            for cb in [Cb::Hello, Cb::Compression, Cb::LoginFinished] {
                assert!(v.login.contains(&cb), "{} lacks {cb:?}", v.id);
            }
        }
    }
}

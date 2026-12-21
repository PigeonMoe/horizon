//! The dedicated server's files and settings, ported from
//! net.minecraft.server.dedicated and net.minecraft.server.players:
//! server.properties, eula.txt, the four user lists, usercache.json and
//! looking players up by name. The game's dedicated server
//! (`horizon-client --dedicated`) reads them, and `horizon-server` manages
//! them; this crate needs neither a window nor the game.
pub mod biome_regions;
pub mod chat_guard;
pub mod durable;
pub mod duration;
pub mod eula;
pub mod exploits;
pub mod json;
pub mod local_zone;
pub mod mob_spawning;
pub mod mod_http;
pub mod old_users;
pub mod pm_sync_envelope;
pub mod pm_sync_spool;
#[cfg(feature = "pm-sync-mysql")]
pub mod pm_sync_store;
pub mod private_file;
pub mod profiles;
pub mod properties;
pub mod transfer_routes;
pub mod user_cache;
pub mod user_lists;
pub mod virtual_operator;

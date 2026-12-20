//! The level's stable UUID for server mods. Native Horizon keeps it in the level's
//! uid.dat. Imported Paper and older PigeonMoe worlds can already have an identity.
use super::Game;
use mod_api::LevelRef;
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

#[path = "native_level_uid/legacy.rs"]
mod legacy;

const UID_FILE: &str = "uid.dat";

fn random_uid() -> u128 {
    horizon_client::save::random_uuid()
        .iter()
        .fold(0u128, |acc, &n| acc << 32 | u128::from(n as u32))
}

/// Publish a whole file without replacing another writer's UUID or a damaged file.
fn publish(folder: &Path, inherited: Option<u128>) -> io::Result<u128> {
    fs::create_dir_all(folder)?;
    let file = folder.join(UID_FILE);
    let nonce = random_uid();
    let uid = inherited.unwrap_or(nonce);
    let part = folder.join(format!("{UID_FILE}.{nonce:032x}.tmp"));
    let mut tmp = fs::File::create_new(&part)?;
    let written = tmp
        .write_all(&uid.to_be_bytes())
        .and_then(|()| tmp.sync_all());
    drop(tmp);
    let linked = written.and_then(|()| fs::hard_link(&part, &file));
    let _ = fs::remove_file(&part);
    match linked {
        Ok(()) => Ok(uid),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let winner = legacy::read_binary(&file)?.ok_or(e)?;
            if inherited.is_some_and(|old| old != winner) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "concurrent uid.dat conflicts with imported world UUID",
                ));
            }
            Ok(winner)
        }
        Err(e) => Err(e),
    }
}

fn read_or_make_uid(world: &Path, dimension: &str) -> io::Result<u128> {
    let folder = horizon_client::save::dimension_dir(world, dimension);
    let current = legacy::read_binary(&folder.join(UID_FILE))?;
    let root = (dimension == "minecraft:overworld").then_some(world);
    let inherited = legacy::read_consistent(&folder, root, current)?;
    match current {
        Some(uid) => Ok(uid),
        None => publish(&folder, inherited),
    }
}

impl Game<'_> {
    /// Refuse conflicting identities instead of exposing an existing level as a new one.
    pub(super) fn level_world_uid(&self, level: LevelRef) -> Option<u128> {
        self.native_level_world(level)?;
        let dimension = level.dimension_id();
        read_or_make_uid(&self.world_dir()?, dimension)
            .inspect_err(|e| log::error!("Cannot resolve world UUID for {dimension}: {e}"))
            .ok()
    }
}

#[cfg(test)]
#[path = "native_level_uid/tests.rs"]
mod tests;

//! Strict, detached reads of terrain that is not currently resident.
use super::*;
use std::io::{self, Error};

impl SaveDir {
    /// Synchronize with the pending map so a sequence number reserved by a
    /// writer cannot be mistaken for an already published record.
    pub fn saved_block_revision(&self) -> io::Result<u64> {
        let _pending = self
            .pending
            .lock()
            .map_err(|_| Error::other("pending writes poisoned"))?;
        Ok(self.sequence.load(Ordering::Relaxed))
    }

    fn read_saved_record(&self, folder: &str, pos: ChunkPos) -> io::Result<Option<NamedTag>> {
        let key = Folder::of(folder);
        let pending = self
            .pending
            .lock()
            .map_err(|_| Error::other("pending writes poisoned"))?
            .get(&(key, pos.x, pos.z))
            .map(|(_, r)| r.clone());
        let result = if let Some(record) = pending {
            record.tag().map(|tag| (*tag).clone())
        } else if let Some(backend) = &self.backend {
            backend
                .read_tag(folder, pos.x, pos.z)
                .map_err(|e| Error::other(e.to_string()))?
        } else {
            let cache = match key {
                Folder::Region => &self.regions,
                Folder::Entities => &self.entity_regions,
                Folder::Poi => &self.poi_regions,
            };
            let region_key = (pos.x >> 5, pos.z >> 5);
            let path = self.region_path(folder, region_key.0, region_key.1);
            let Some(region) = cached_region(cache, region_key, &path, false)
                .map_err(|e| Error::other(e.to_string()))?
            else {
                return Ok(None);
            };
            let record = region
                .lock()
                .map_err(|_| Error::other("region poisoned"))?
                .read_checked(pos)?;
            record.map(|r| r.nbt(Limits::saved())).transpose()?
        };
        let Some(mut root) = result else {
            return Ok(None);
        };
        self.upgrade_record(key, &mut root)
            .map_err(|e| Error::other(e.to_string()))?;
        Ok(Some(root))
    }

    /// Inspect a full saved terrain record, preferring a pending write to its region record.
    /// No residency or runtime registration changes.
    pub fn read_saved_block_column(
        &self,
        pos: ChunkPos,
    ) -> std::io::Result<Option<horizon_world::chunk::ChunkData>> {
        self.checked_full_root(pos)?
            .map(horizon_world::chunk::ChunkData::new)
            .transpose()
    }

    fn checked_full_root(&self, pos: ChunkPos) -> std::io::Result<Option<NamedTag>> {
        use std::io::{Error, ErrorKind};
        let Some(root) = self.read_saved_record("region", pos)? else {
            return Ok(None);
        };
        let status = chunk_status(&root.tag)
            .ok_or_else(|| Error::new(ErrorKind::InvalidData, "missing saved chunk status"))?;
        let status = ChunkStatus::parse(&status)?;
        if status != ChunkStatus::Full {
            return Ok(None);
        }
        if root.tag.get("xPos") != Some(&Tag::Int(pos.x))
            || root.tag.get("zPos") != Some(&Tag::Int(pos.z))
            || root
                .tag
                .get("sections")
                .is_some_and(|sections| !matches!(sections, Tag::List(_)))
        {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "invalid saved chunk position or sections",
            ));
        }
        Ok(Some(root))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn saved_block_column_distinguishes_pending_complete_missing_and_bad_records() {
        use super::*;

        let root = std::env::temp_dir().join(format!(
            "horizon-saved-block-column-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let save = SaveDir::new(root.clone(), LevelShape::OVERWORLD);
        let pos = BlockPos::new(-17, 64, -33);
        let chunk = pos.chunk();
        let record = |block: &str, status: ChunkStatus, stored: ChunkPos| NamedTag {
            name: "".into(),
            tag: Tag::compound([
                ("DataVersion", Tag::Int(WORLD_DATA_VERSION)),
                ("xPos", Tag::Int(stored.x)),
                ("zPos", Tag::Int(stored.z)),
                ("Status", status.to_nbt()),
                (
                    "sections",
                    Tag::List(vec![Tag::compound([
                        ("Y", Tag::Byte((pos.y >> 4) as i8)),
                        (
                            "block_states",
                            Tag::compound([(
                                "palette",
                                Tag::List(vec![
                                    BlockState {
                                        name: block.to_owned(),
                                        properties: Default::default(),
                                    }
                                    .to_nbt(),
                                ]),
                            )]),
                        ),
                    ])]),
                ),
                (ATTACHMENTS_KEY, Tag::compound([("example", string(block))])),
            ]),
        };
        let read = || save.read_saved_block_column(chunk);
        assert!(read().unwrap().is_none() && !root.exists());
        save.write_records(
            "region",
            vec![(
                (chunk.x, chunk.z),
                Some(record("minecraft:stone", ChunkStatus::Full, chunk)),
            )],
            true,
        )
        .unwrap();
        let expect = |name| {
            let saved = read().unwrap().unwrap();
            assert_eq!(saved.block(pos).unwrap().unwrap().name, name);
            assert_eq!(
                text(
                    saved
                        .root()
                        .tag
                        .get(ATTACHMENTS_KEY)
                        .unwrap()
                        .get("example")
                )
                .as_deref(),
                Some(name)
            );
        };
        expect("minecraft:stone");
        let install = |value| {
            save.pending
                .lock()
                .unwrap()
                .insert((Folder::Region, chunk.x, chunk.z), (2, value));
        };
        install(Record::Tag(Arc::new(record(
            "example:machine",
            ChunkStatus::Full,
            chunk,
        ))));
        expect("example:machine");
        install(Record::Tag(Arc::new(record(
            "minecraft:stone",
            ChunkStatus::Features,
            chunk,
        ))));
        assert!(read().unwrap().is_none());
        install(Record::Tag(Arc::new(record(
            "minecraft:stone",
            ChunkStatus::Full,
            ChunkPos::new(9, 9),
        ))));
        assert_eq!(read().unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        install(Record::Delete);
        assert!(read().unwrap().is_none());

        let bad_region = save.region_path("region", 1, 0);
        let mut header = vec![0; 8192];
        // Slot zero points inside its own header, not to a chunk.
        header[..4].copy_from_slice(&0x0000_0101_u32.to_be_bytes());
        fs::write(bad_region, header).unwrap();
        let bad = ChunkPos::new(32, 0);
        assert!(save.raw_chunk(bad.x, bad.z).is_none());
        assert!(save.read_saved_block_column(bad).is_err());
        assert!(
            save.read_saved_block_column(ChunkPos::new(33, 0))
                .unwrap()
                .is_none()
        );
        fs::create_dir(save.region_path("region", 2, 0)).unwrap();
        let inaccessible = ChunkPos::new(64, 0);
        assert!(save.raw_chunk(inaccessible.x, inaccessible.z).is_none());
        assert!(save.read_saved_block_column(inaccessible).is_err());
        drop(save);
        fs::remove_dir_all(root).unwrap();
    }
}

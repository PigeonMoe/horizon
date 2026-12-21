//! Strict, detached reads of terrain that is not currently resident.
use super::*;
use std::io::{self, Error};

/// A prepared saved Full column. It is tied to this opening of the save and the
/// writes that were authoritative when the read began.
pub struct ExistingFullChunk {
    chunk: Chunk,
    has_legacy_entities: bool,
    save: std::sync::Weak<SaveDir>,
    revision: u64,
}

#[derive(Debug)]
pub enum ExistingFullRefusal {
    /// This save was reopened or its queued contents changed. A new read is required.
    Stale,
    /// The terrain still owns legacy entity tags. The full entity migration path
    /// must move these tags before a temporary install can write to the entity region.
    LegacyEntities,
    /// The pending writes could not be checked for changes.
    Read(std::io::Error),
}

impl ExistingFullChunk {
    /// Consume a disk result at the level-owner barrier. A live column in this
    /// instance takes precedence over the saved image. Only a validated existing
    /// column is returned for installation, and no world is changed here.
    pub fn claim(
        self,
        current: &Arc<SaveDir>,
        is_resident: impl FnOnce(ChunkPos) -> bool,
    ) -> std::result::Result<Option<Chunk>, ExistingFullRefusal> {
        use ExistingFullRefusal::{LegacyEntities, Read, Stale};

        if !self.save.ptr_eq(&Arc::downgrade(current)) {
            return Err(Stale);
        }
        let pos = ChunkPos::new(self.chunk.x, self.chunk.z);
        if is_resident(pos) {
            return Ok(None);
        }
        if self.revision != current.saved_block_revision().map_err(Read)? {
            return Err(Stale);
        }
        if self.has_legacy_entities {
            return Err(LegacyEntities);
        }
        Ok(Some(self.chunk))
    }
}

impl SaveDir {
    /// Prepare exactly one existing Full chunk for the server's regular installation and
    /// removal paths. A missing or proto terrain record is absent. An invalid terrain or
    /// entity record is an error, so a temporary install cannot overwrite unreadable data.
    /// No generation, entity admission, or residency changes occur here.
    pub fn load_existing_full(
        self: &Arc<Self>,
        pos: ChunkPos,
        registry: &BlockRegistry,
        biomes: &Biomes,
    ) -> std::io::Result<Option<ExistingFullChunk>> {
        use std::io::{Error, ErrorKind};

        let revision = self.saved_block_revision()?;
        let Some(root) = self.checked_full_root(pos)? else {
            return Ok(None);
        };
        // Normal gameplay loading tolerates malformed palettes as air. A temporary
        // column might be saved by a load listener, so it cannot take that fallback.
        let context = BackendContext {
            registry,
            biomes,
            tables: self.tables.get().map(Arc::as_ref),
            shape: self.shape,
        };
        conversion::validate_saved_sections(&root, &context)
            .map_err(|e| Error::new(ErrorKind::InvalidData, e.to_string()))?;
        let legacy = match root.tag.get("entities") {
            None => &[][..],
            Some(Tag::List(list)) => &list[..],
            Some(_) => {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "invalid legacy entities",
                ));
            }
        };
        let entities = self.read_saved_record("entities", pos)?;
        let mut current = &[][..];
        if let Some(entities) = &entities {
            let matches_pos = matches!(
                entities.tag.get("Position"),
                Some(Tag::IntArray(at)) if at.as_slice() == [pos.x, pos.z]
            );
            if let (true, Some(Tag::List(list))) = (matches_pos, entities.tag.get("Entities")) {
                current = list;
            } else {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "invalid saved entity chunk",
                ));
            }
        }
        if legacy
            .iter()
            .chain(current)
            .any(|entity| !matches!(entity, Tag::Compound(_)))
        {
            return Err(Error::new(ErrorKind::InvalidData, "invalid saved entity"));
        }
        self.intern_record_fluids("region", &root);
        let mut chunk = self
            .decode_full_chunk(&root, registry, biomes)
            .ok_or_else(|| Error::new(ErrorKind::InvalidData, "invalid saved full chunk"))?;
        conversion::validate_decoded_contents(&root.tag, &chunk, &context)
            .map_err(|e| Error::new(ErrorKind::InvalidData, e.to_string()))?;
        for section in &mut chunk.sections {
            Arc::make_mut(section).compact();
        }
        chunk.entities = legacy.iter().chain(current).cloned().collect();
        Ok(Some(ExistingFullChunk {
            chunk,
            has_legacy_entities: !legacy.is_empty(),
            save: Arc::downgrade(self),
            revision,
        }))
    }

    /// A failed or fenced enqueue leaves the authoritative entity row unchanged.
    /// A scoped operation never legitimately deletes an entire entity row.
    pub fn save_retiring_entities(
        &self,
        key: (i32, i32),
        entities: Vec<Tag>,
        fence: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<()> {
        if entities.is_empty()
            || self
                .failed_entity_reads
                .lock()
                .map_err(|_| "failed entity reads poisoned")?
                .contains(&key)
        {
            return Err("refusing unsafe temporary entity retirement".into());
        }
        let tag = NamedTag {
            name: "".into(),
            tag: Tag::compound([
                ("DataVersion", Tag::Int(WORLD_DATA_VERSION)),
                ("Position", Tag::IntArray(vec![key.0, key.1])),
                ("Entities", Tag::List(entities)),
            ]),
        };
        self.queue_retiring_entities(key, Record::Tag(Arc::new(tag)), fence)
    }

    /// Synchronize with the pending map so a sequence number reserved by a
    /// writer cannot be mistaken for an already published record.
    pub fn saved_block_revision(&self) -> io::Result<u64> {
        let _pending = self
            .pending
            .lock()
            .map_err(|_| Error::other("pending writes poisoned"))?;
        Ok(self.sequence.load(Ordering::Relaxed))
    }

    pub(super) fn read_saved_record(
        &self,
        folder: &str,
        pos: ChunkPos,
    ) -> io::Result<Option<NamedTag>> {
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

    #[test]
    fn existing_full_materialization_requires_a_complete_terrain_and_entity_source() {
        use super::*;

        let (_, biomes) = loot_tests::fixture();
        let root = std::env::temp_dir().join(format!(
            "horizon-saved-full-materialize-{}",
            std::process::id(),
        ));
        let save = Arc::new(SaveDir::new(root.clone(), LevelShape::OVERWORLD));
        let names = ["minecraft:air", "minecraft:stone", "minecraft:water"];
        let registry = BlockRegistry::from_nbt(&Tag::compound([
            ("DataVersion", Tag::Int(WORLD_DATA_VERSION)),
            (
                "states",
                Tag::List(
                    names
                        .map(|name| Tag::compound([("id", string(name))]))
                        .to_vec(),
                ),
            ),
            (
                "defaults",
                Tag::compound(
                    names
                        .into_iter()
                        .enumerate()
                        .map(|(i, name)| (name, Tag::Int(i as i32))),
                ),
            ),
        ]))
        .unwrap();
        let col = ChunkPos::new(-2, 3);
        let pig = Tag::compound([("id", string("minecraft:pig"))]);
        let sheep = Tag::compound([("id", string("minecraft:sheep"))]);
        let goat = Tag::compound([("id", string("minecraft:goat"))]);
        let record = |status: Option<ChunkStatus>, block| {
            let mut tag = Tag::compound([
                ("DataVersion", Tag::Int(WORLD_DATA_VERSION)),
                ("xPos", Tag::Int(col.x)),
                ("zPos", Tag::Int(col.z)),
                (
                    "sections",
                    Tag::List(vec![Tag::compound([
                        ("Y", Tag::Byte(4)),
                        (
                            "block_states",
                            Tag::compound([(
                                "palette",
                                Tag::List(vec![
                                    BlockState {
                                        name: block,
                                        properties: Default::default(),
                                    }
                                    .to_nbt(),
                                ]),
                            )]),
                        ),
                    ])]),
                ),
                ("entities", Tag::List(vec![pig.clone()])),
            ]);
            if let (Tag::Compound(root), Some(status)) = (&mut tag, status) {
                root.insert("Status".into(), status.to_nbt());
            }
            NamedTag {
                name: "".into(),
                tag,
            }
        };
        let pending = |folder, value| {
            save.pending
                .lock()
                .unwrap()
                .insert((folder, col.x, col.z), (1, value));
        };
        let read = || save.load_existing_full(col, &registry, &biomes);
        assert!(read().unwrap().is_none());
        pending(
            Folder::Region,
            Record::Tag(Arc::new(record(
                Some(ChunkStatus::Features),
                "minecraft:stone".into(),
            ))),
        );
        assert!(read().unwrap().is_none());
        pending(
            Folder::Region,
            Record::Tag(Arc::new(record(
                Some(ChunkStatus::Full),
                "example:missing_mod_block".into(),
            ))),
        );
        assert!(
            read().is_err(),
            "ordinary palette fallback must not quietly replace unknown blocks with air"
        );
        pending(
            Folder::Region,
            Record::Tag(Arc::new(record(None, "minecraft:stone".into()))),
        );
        assert!(
            read().is_err(),
            "a materialized column requires explicit Full status"
        );

        // A duplicate section could silently overwrite the original while decoding.
        let mut duplicate = record(Some(ChunkStatus::Full), "minecraft:stone".into());
        let Tag::Compound(fields) = &mut duplicate.tag else {
            unreachable!()
        };
        let Some(Tag::List(sections)) = fields.get_mut(&"sections".into()) else {
            unreachable!()
        };
        sections.push(sections[0].clone());
        pending(Folder::Region, Record::Tag(Arc::new(duplicate)));
        assert!(read().is_err());

        save.write_records(
            "region",
            vec![(
                (col.x, col.z),
                Some(record(Some(ChunkStatus::Full), "minecraft:stone".into())),
            )],
            true,
        )
        .unwrap();
        save.save_entities(vec![((col.x, col.z), vec![sheep])])
            .unwrap();
        pending(
            Folder::Region,
            Record::Tag(Arc::new(record(
                Some(ChunkStatus::Full),
                "minecraft:water".into(),
            ))),
        );
        let entity_record = |entities| {
            Record::Tag(Arc::new(NamedTag {
                name: "".into(),
                tag: Tag::compound([
                    ("DataVersion", Tag::Int(WORLD_DATA_VERSION)),
                    ("Position", Tag::IntArray(vec![col.x, col.z])),
                    ("Entities", entities),
                ]),
            }))
        };
        pending(
            Folder::Entities,
            entity_record(Tag::List(vec![goat.clone()])),
        );
        let material = read().unwrap().unwrap();
        assert!(material.has_legacy_entities);
        assert!(matches!(
            read().unwrap().unwrap().claim(&save, |_| false),
            Err(ExistingFullRefusal::LegacyEntities)
        ));
        let loaded = material.chunk;
        assert_eq!(
            loaded.block(0, 64, 0),
            registry.default_state("minecraft:water").unwrap()
        );
        assert_eq!(loaded.entities, vec![pig.clone(), goat]);
        assert!(!loaded.generated && !loaded.fresh);

        pending(Folder::Entities, Record::Delete);
        assert_eq!(read().unwrap().unwrap().chunk.entities, vec![pig.clone()]);
        pending(Folder::Entities, entity_record(string("corrupt")));
        assert!(
            read().is_err(),
            "a failed entity read must not become an empty entity save"
        );

        let mut modern = record(Some(ChunkStatus::Full), "minecraft:water".into());
        *modern.tag.get_mut("entities").unwrap() = Tag::List(Vec::new());
        pending(Folder::Region, Record::Tag(Arc::new(modern)));
        let cow = Tag::compound([("id", string("minecraft:cow"))]);
        pending(
            Folder::Entities,
            entity_record(Tag::List(vec![cow.clone()])),
        );
        let claimed = read()
            .unwrap()
            .unwrap()
            .claim(&save, |_| false)
            .unwrap()
            .unwrap();
        assert_eq!(claimed.entities, vec![cow]);
        assert_eq!(
            claimed.block(0, 64, 0),
            registry.default_state("minecraft:water").unwrap()
        );
        drop(save);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn existing_full_claim_prioritizes_live_in_the_same_save_instance_only() {
        use super::*;

        let root = std::env::temp_dir().join("horizon-existing-full-claim");
        let first = Arc::new(SaveDir::new(root.clone(), LevelShape::OVERWORLD));
        let reopened = Arc::new(SaveDir::new(root, LevelShape::OVERWORLD));
        let pos = ChunkPos::new(-2, 3);
        let prepare = || ExistingFullChunk {
            chunk: Chunk::empty(pos.x, pos.z),
            has_legacy_entities: false,
            save: Arc::downgrade(&first),
            revision: first.saved_block_revision().unwrap(),
        };
        assert!(matches!(
            prepare().claim(&reopened, |_| unreachable!()),
            Err(ExistingFullRefusal::Stale)
        ));
        let stale = prepare();
        first.sequence.fetch_add(1, Ordering::Relaxed);
        assert!(matches!(
            stale.claim(&first, |_| false),
            Err(ExistingFullRefusal::Stale)
        ));
        let stale = prepare();
        first.sequence.fetch_add(1, Ordering::Relaxed);
        assert!(matches!(
            stale.claim(&first, |asked| asked == pos),
            Ok(None)
        ));
        assert!(matches!(
            prepare().claim(&first, |_| false),
            Ok(Some(chunk)) if (chunk.x, chunk.z) == (pos.x, pos.z)
        ));
    }
}

//! Refusals of reads through a level handle.

/// Why a `LevelRef` read cannot return its requested state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
#[derive(horizon_mod_api_macros::Wire)]
pub enum LevelReadError {
    /// The handle's level is gone or has been reopened.
    Stale,
    /// The state is not readable from this side or phase.
    Unavailable,
}

impl crate::NoBackend for LevelReadError {
    fn no_backend() -> Self {
        Self::Unavailable
    }
}

/// Which persisted attachment to read alongside a block's saved identity.
#[derive(Clone, Debug, PartialEq, Eq, horizon_mod_api_macros::Wire)]
#[non_exhaustive]
pub enum SavedBlockAttachment {
    /// The chunk's attachment as a whole.
    Chunk,
    /// One compound-valued entry in the chunk attachment.
    ChunkEntry(String),
    /// The attachment on the physical block entity at the requested position.
    BlockEntity,
}

/// A detached read of one persisted block and the caller's attachment.
#[derive(Clone, Debug, PartialEq, horizon_mod_api_macros::Wire)]
pub struct SavedBlock {
    /// The block's namespaced resource id stored in this column.
    pub block: String,
    /// The selected persisted value, if that holder and entry were saved.
    pub attachment: Option<crate::Compound>,
}

/// Outcome of reading one material with brief Full terrain residency.
#[derive(Clone, Debug, PartialEq, Eq, horizon_mod_api_macros::Wire)]
#[non_exhaustive]
pub enum ExistingFullBlock {
    /// The server will process the read at its next available level barrier.
    Waiting,
    /// No Full saved column exists at this position.
    Absent,
    /// The current live block, or the material observed while its saved column was resident.
    Present(String),
}

/// Exact physical identity required to replace a mod's saved block entity.
#[derive(Clone, Debug, PartialEq, horizon_mod_api_macros::Wire)]
pub struct SavedBlockEntityMarker {
    /// The block entity's actual block resource id.
    pub carrier: crate::Identifier,
    /// The caller-owned persisted attachment name.
    pub marker: crate::Identifier,
    /// The complete saved value, including the caller's placement generation.
    pub expected: crate::Compound,
}

/// A retained receipt for one conditional saved Full block replacement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, horizon_mod_api_macros::Wire)]
#[non_exhaustive]
pub enum SavedBlockReplacement {
    /// The server has not reached an available level barrier.
    Waiting,
    /// The standard block write changed the block.
    Applied,
    /// The original saved or live installation no longer matches.
    Changed,
    /// The requested write could not be made under ordinary level rules.
    Refused,
}

/// An optional native effect of an applied saved Full replacement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, horizon_mod_api_macros::Wire)]
#[non_exhaustive]
pub enum SavedBlockReplacementEffect {
    /// A source-less block explosion at the replaced position with radius zero
    /// and no fire. The normal explosion policy may cancel it.
    ZeroRadiusExplosion,
}

/// The physical holder of a mod-owned inventory marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, horizon_mod_api_macros::Wire)]
pub enum InventoryMarkerHolder {
    /// A block entity at the endpoint position.
    BlockEntity,
    /// The entry named `x,y,z` in the endpoint's chunk attachment, using its actual coordinates.
    ChunkEntry,
}

/// Expected installation identity of one endpoint of a mod-owned inventory transfer.
#[derive(Clone, Debug, PartialEq, horizon_mod_api_macros::Wire)]
pub struct InventoryTransferEndpoint {
    /// The block position to verify in the level passed to the policy check.
    pub position: [i32; 3],
    /// The actual block resource id, including its namespace.
    pub carrier: crate::Identifier,
    /// The caller-owned persisted attachment to check.
    pub marker: crate::Identifier,
    /// The physical holder in which that marker must exist at this position.
    pub holder: InventoryMarkerHolder,
    /// The full persisted marker, including any installation generation the caller uses.
    pub expected: crate::Compound,
}

/// Why authoritative saved block access could not proceed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, horizon_mod_api_macros::Wire)]
#[non_exhaustive]
pub enum SavedBlockReadError {
    /// The named level is stale or has been reopened.
    Stale,
    /// This side or phase has no authoritative save.
    Unavailable,
    /// The position is outside the level's bounds.
    InvalidPosition,
    /// The attachment key is invalid or outside the calling mod's namespace.
    ForeignAttachment,
    /// The column is resident. Use the normal live block and attachment reads.
    Resident,
    /// This tick's read budget was used. Retry in a later server tick.
    Busy,
    /// The record could not be read or decoded. This is distinct from a missing record.
    ReadFailed,
    /// A replacement state cannot be used in the current block registry.
    InvalidBlockState,
}

impl From<crate::BlockStateError> for SavedBlockReadError {
    fn from(_: crate::BlockStateError) -> Self {
        Self::InvalidBlockState
    }
}

impl crate::NoBackend for SavedBlockReadError {
    fn no_backend() -> Self {
        Self::Unavailable
    }
}

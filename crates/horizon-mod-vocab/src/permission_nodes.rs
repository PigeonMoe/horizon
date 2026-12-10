//! Shared values for the server's named permission service.
use crate::{PlayerRef, Text};
use std::{borrow::Cow, collections::BTreeMap, marker::PhantomData};

/// The value type is part of a permission node's identity.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, horizon_mod_api_macros::Wire,
)]
pub enum PermissionValueKind {
    /// A Boolean decision.
    Bool,
    /// A signed integer.
    Integer,
    /// A string.
    String,
    /// A text component.
    Text,
}

/// The concrete value returned by a resolver, including across the mod boundary.
#[derive(Clone, Debug, PartialEq, horizon_mod_api_macros::Wire)]
pub enum PermissionValue {
    /// A Boolean decision.
    Bool(bool),
    /// A signed integer.
    Integer(i64),
    /// A string.
    String(String),
    /// A text component.
    Text(Text),
}

impl PermissionValue {
    /// The type of this value.
    pub fn kind(&self) -> PermissionValueKind {
        match self {
            Self::Bool(_) => PermissionValueKind::Bool,
            Self::Integer(_) => PermissionValueKind::Integer,
            Self::String(_) => PermissionValueKind::String,
            Self::Text(_) => PermissionValueKind::Text,
        }
    }
}

mod sealed {
    pub trait Sealed {}
}

/// A value that a typed permission node or context key can carry.
pub trait PermissionValueType: sealed::Sealed + Sized {
    /// This Rust type's permission value kind.
    const KIND: PermissionValueKind;
    /// Wrap this value for a handler or transport.
    #[doc(hidden)]
    fn into_permission_value(self) -> PermissionValue;
    /// Recover this type from a handler or transport response.
    #[doc(hidden)]
    fn from_permission_value(value: &PermissionValue) -> Option<&Self>;
    /// Extract an owned result without copying its payload.
    #[doc(hidden)]
    fn take_permission_value(value: PermissionValue) -> Result<Self, PermissionValueKind>;
}

macro_rules! permission_value_type {
    ($type:ty, $variant:ident) => {
        impl sealed::Sealed for $type {}

        impl PermissionValueType for $type {
            const KIND: PermissionValueKind = PermissionValueKind::$variant;

            fn into_permission_value(self) -> PermissionValue {
                PermissionValue::$variant(self)
            }

            fn from_permission_value(value: &PermissionValue) -> Option<&Self> {
                match value {
                    PermissionValue::$variant(value) => Some(value),
                    _ => None,
                }
            }

            fn take_permission_value(value: PermissionValue) -> Result<Self, PermissionValueKind> {
                match value {
                    PermissionValue::$variant(value) => Ok(value),
                    value => Err(value.kind()),
                }
            }
        }
    };
}

permission_value_type!(bool, Bool);
permission_value_type!(i64, Integer);
permission_value_type!(String, String);
permission_value_type!(Text, Text);

/// A permission node's case-sensitive name and declared value kind.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, horizon_mod_api_macros::Wire)]
pub struct PermissionKey {
    /// The dot-separated name. Registration validates the name.
    pub name: String,
    /// The registered node's value kind.
    pub kind: PermissionValueKind,
}

/// Compile-time handle for the named node with value type `T`.
///
/// Naming a node does not register it. The owning server must gather its declaration.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
// no wire: a typed SDK handle; its PermissionKey is sent over wire.
pub struct PermissionNode<T> {
    name: Cow<'static, str>,
    value: PhantomData<fn() -> T>,
}

impl<T: PermissionValueType> PermissionNode<T> {
    /// Name the typed node. Matching names and types refer to the same declaration.
    pub const fn new(name: &'static str) -> Self {
        Self {
            name: Cow::Borrowed(name),
            value: PhantomData,
        }
    }

    /// Name a node whose typed identity is derived from server data.
    pub fn owned(name: String) -> Self {
        Self {
            name: Cow::Owned(name),
            value: PhantomData,
        }
    }

    /// The wire identity of this node.
    pub fn key(&self) -> PermissionKey {
        PermissionKey {
            name: self.name.to_string(),
            kind: T::KIND,
        }
    }
}

/// A key for a dynamic context supplied with a permission query.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
// no wire: a typed SDK handle; its PermissionKey describes the wire value.
pub struct PermissionContextKey<T> {
    name: &'static str,
    value: PhantomData<fn() -> T>,
}

impl<T: PermissionValueType> PermissionContextKey<T> {
    /// Name a context whose serialized value has type `T`.
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            value: PhantomData,
        }
    }

    /// The name and serialization kind used in a node declaration.
    pub fn key(&self) -> PermissionKey {
        PermissionKey {
            name: self.name.to_owned(),
            kind: T::KIND,
        }
    }
}

/// Values supplied by the caller, keyed by name and serialization kind.
#[derive(Clone, Debug, Default, PartialEq, horizon_mod_api_macros::Wire)]
pub struct PermissionContexts {
    values: BTreeMap<PermissionKey, PermissionValue>,
}

impl PermissionContexts {
    /// Supply a context value, replacing any previous value of the same name and kind.
    pub fn insert<T: PermissionValueType>(&mut self, key: &PermissionContextKey<T>, value: T) {
        self.values.insert(key.key(), value.into_permission_value());
    }

    /// Read a supplied value. A declared key may be absent.
    pub fn get<T: PermissionValueType>(&self, key: &PermissionContextKey<T>) -> Option<&T> {
        self.values
            .get(&key.key())
            .and_then(T::from_permission_value)
    }

    /// Copy just the declared contexts and reject a wrongly encoded declared value.
    #[doc(hidden)]
    pub fn declared<'a>(
        &self,
        keys: impl IntoIterator<Item = &'a PermissionKey>,
    ) -> Result<Self, PermissionKey> {
        let mut contexts = Self::default();
        for key in keys {
            if let Some(value) = self.values.get(key) {
                if value.kind() != key.kind {
                    return Err(key.clone());
                }
                contexts.values.insert(key.clone(), value.clone());
            }
        }
        Ok(contexts)
    }
}

/// Which player a server permission question is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, horizon_mod_api_macros::Wire)]
pub enum PermissionTarget {
    /// An online handle which must belong to the querying server.
    Online(PlayerRef),
    /// A UUID, with an online handle found on the querying server when available.
    Uuid(u128),
}

/// A failed query. Answers of all types use the same explicit failure channel.
#[derive(Debug, PartialEq, Eq, horizon_mod_api_macros::Wire)]
pub struct PermissionQueryError {
    /// The exact typed node that was requested.
    pub node: PermissionKey,
    /// The selected policy, if this logical server had completed collection.
    pub handler: Option<String>,
    /// Why the policy could not give an answer.
    pub failure: PermissionQueryFailure,
}

/// Why a permission query could not return its declared value.
#[derive(Debug, PartialEq, Eq, horizon_mod_api_macros::Wire)]
pub enum PermissionQueryFailure {
    /// The server has no initialized service.
    Unavailable,
    /// The typed node was never registered on this server.
    Unregistered,
    /// The online handle is not a current player handle from this server.
    WrongServerPlayer,
    /// A declared context has a different encoded value kind.
    InvalidContext(PermissionKey),
    /// The returned value has the wrong kind.
    InvalidValue(PermissionValueKind),
    /// The selected policy returned an error or its callback failed.
    Handler(String),
    /// This query re-entered the service or was the enclosing query.
    Recursive,
}

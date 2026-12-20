//! Save-wide data. Region games clone Level; the committed map stays with the save.
//! An item transaction works on a private copy. No mutex guard crosses a mod call.
use super::{AttachmentAccess, AttachmentError, AttachmentHost, Attachments, Holder, Tag};
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Debug, Default)]
struct State {
    contents: Attachments,
    invalid: Option<Tag>,
    present: bool,
    reserved: bool,
}

#[doc(hidden)]
#[derive(Clone, Debug, Default)]
pub struct ServerAttachments(Arc<Mutex<State>>);

impl ServerAttachments {
    pub fn read(tag: Option<&Tag>) -> Self {
        let mut state = State::default();
        match tag {
            Some(Tag::Compound(map)) => {
                state.contents = Attachments::from_nbt(map.clone());
                state.present = true;
            }
            Some(other) => state.invalid = Some(other.clone()),
            None => {}
        }
        Self(Arc::new(Mutex::new(state)))
    }

    /// Save only committed data. Preserve malformed tags even if a mod tried to access them.
    pub fn saved(&self) -> Option<Tag> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tag) = &state.invalid {
            return Some(tag.clone());
        }
        let data = state.contents.to_nbt();
        state.present |= !data.is_empty();
        state.present.then_some(Tag::Compound(data))
    }

    fn available(&self) -> Result<MutexGuard<'_, State>, AttachmentError> {
        let state = self.0.lock().map_err(|_| AttachmentError::HolderBusy)?;
        if state.invalid.is_some() {
            return Err(AttachmentError::InvalidNamespace);
        }
        if state.reserved {
            return Err(AttachmentError::HolderBusy);
        }
        Ok(state)
    }

    pub fn contents(&self) -> Result<AttachmentMap<'_>, AttachmentError> {
        Ok(AttachmentMap(Borrow::Shared(self.available()?)))
    }

    /// A failed or unwound transaction drops its reservation without publishing any contents.
    pub fn begin(&self) -> Result<ServerEdit, AttachmentError> {
        let mut state = self.available()?;
        let contents = state.contents.clone();
        state.reserved = true;
        Ok(ServerEdit {
            lease: Arc::new(Reservation(self.clone())),
            contents,
        })
    }
}

struct Reservation(ServerAttachments);
impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.0.lock().unwrap_or_else(|e| e.into_inner()).reserved = false;
    }
}

/// Each inner transaction inherits the draft, sharing only the reservation.
/// An inner commit replaces the parent's draft, an abort simply drops its copy.
#[doc(hidden)]
#[derive(Clone)]
pub struct ServerEdit {
    lease: Arc<Reservation>,
    contents: Attachments,
}

impl ServerEdit {
    pub fn matches(&self, store: &ServerAttachments) -> bool {
        Arc::ptr_eq(&self.lease.0.0, &store.0)
    }

    pub fn contents(&mut self) -> AttachmentMap<'_> {
        AttachmentMap(Borrow::Local(&mut self.contents))
    }

    pub fn view(&self) -> &Attachments {
        &self.contents
    }

    pub fn commit(self) {
        let old = {
            let mut state = self.lease.0.0.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut state.contents, self.contents)
        };
        drop(old);
    }
}

enum Borrow<'a> {
    Local(&'a mut Attachments),
    Shared(MutexGuard<'a, State>),
}

#[doc(hidden)]
pub struct AttachmentMap<'a>(Borrow<'a>);

impl<'a> AttachmentMap<'a> {
    pub fn local(map: &'a mut Attachments) -> Self {
        Self(Borrow::Local(map))
    }
}
impl Deref for AttachmentMap<'_> {
    type Target = Attachments;
    fn deref(&self) -> &Self::Target {
        match &self.0 {
            Borrow::Local(map) => map,
            Borrow::Shared(guard) => &guard.contents,
        }
    }
}
impl DerefMut for AttachmentMap<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match &mut self.0 {
            Borrow::Local(map) => map,
            Borrow::Shared(guard) => &mut guard.contents,
        }
    }
}

pub(super) fn map<H: AttachmentHost + ?Sized>(
    host: &mut H,
    holder: Holder,
    access: AttachmentAccess,
) -> Result<AttachmentMap<'_>, AttachmentError> {
    if holder == Holder::Server {
        host.server_attachments(access)
    } else {
        host.attachments(holder, access).map(AttachmentMap::local)
    }
}

/// A read-only callback can inspect its own draft, never a different region's draft.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum ServerView<'a> {
    Committed(&'a ServerAttachments),
    Draft(&'a Attachments),
}
impl ServerView<'_> {
    pub fn read<T>(self, f: impl FnOnce(&Attachments) -> T) -> Result<T, AttachmentError> {
        match self {
            Self::Draft(map) => Ok(f(map)),
            Self::Committed(store) => {
                let state = store.0.lock().map_err(|_| AttachmentError::HolderBusy)?;
                if state.invalid.is_some() {
                    return Err(AttachmentError::InvalidNamespace);
                }
                Ok(f(&state.contents))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attachments::{AttachmentCodec, AttachmentType, Compound};

    const BAG: AttachmentType<Compound> = AttachmentType {
        namespace: "bags",
        name: "user",
        default: Compound::new,
        codec: Some(AttachmentCodec {
            encode: |data| Ok(data.clone()),
            decode: |data| Ok(data.clone()),
        }),
        sync: false,
        copy_on_death: false,
    };
    fn value(n: i32) -> Compound {
        Compound::from([("items".into(), Tag::Int(n))])
    }

    impl AttachmentHost for ServerAttachments {
        fn attachments(
            &mut self,
            _: Holder,
            _: AttachmentAccess,
        ) -> Result<&mut Attachments, AttachmentError> {
            Err(AttachmentError::MissingHolder)
        }
        fn server_attachments(
            &mut self,
            _: AttachmentAccess,
        ) -> Result<AttachmentMap<'_>, AttachmentError> {
            self.contents()
        }
    }

    #[test]
    fn one_store_per_save_and_no_partial_or_lost_region_writes() {
        let mut server = ServerAttachments::default();
        let mut other = ServerAttachments::default();
        let mut region = server.clone();
        BAG.set(&mut server, Holder::Server, value(1)).unwrap();
        assert_eq!(
            BAG.get_existing(&mut region, Holder::Server),
            Ok(Some(value(1)))
        );
        assert_eq!(BAG.get_existing(&mut other, Holder::Server), Ok(None));
        let mut transaction = server.begin().unwrap();
        BAG.set(&mut *transaction.contents(), Holder::Server, value(2))
            .unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                assert_eq!(
                    BAG.set(&mut region, Holder::Server, value(99)),
                    Err(AttachmentError::HolderBusy)
                );
                let mut snapshot = ServerAttachments::read(region.saved().as_ref());
                assert_eq!(
                    BAG.get_existing(&mut snapshot, Holder::Server),
                    Ok(Some(value(1)))
                );
                BAG.set(&mut other, Holder::Server, value(9)).unwrap();
            });
        });
        let mut inner = transaction.clone();
        BAG.set(&mut *inner.contents(), Holder::Server, value(3))
            .unwrap();
        drop(inner);
        transaction.commit();
        assert_eq!(
            BAG.get_existing(&mut region, Holder::Server),
            Ok(Some(value(2)))
        );
        assert_eq!(
            BAG.get_existing(&mut other, Holder::Server),
            Ok(Some(value(9)))
        );
        let mut rolled_back = region.begin().unwrap();
        BAG.remove(&mut *rolled_back.contents(), Holder::Server)
            .unwrap();
        drop(rolled_back);
        assert_eq!(BAG.remove(&mut server, Holder::Server), Ok(Some(value(2))));
        let mut reloaded = ServerAttachments::read(region.saved().as_ref());
        assert_eq!(BAG.get_existing(&mut reloaded, Holder::Server), Ok(None));
    }

    #[test]
    fn save_wide_attachments_never_publish_to_clients_or_copy_on_death() {
        let mut store = ServerAttachments::default();
        let synced = AttachmentType { sync: true, ..BAG };
        let copied = AttachmentType {
            copy_on_death: true,
            ..BAG
        };
        assert_eq!(
            synced.set(&mut store, Holder::Server, value(7)),
            Err(AttachmentError::InvalidSyncPolicy)
        );
        assert_eq!(
            synced.sync_data(&mut store, Holder::Server),
            Err(AttachmentError::InvalidSyncPolicy)
        );
        assert_eq!(
            copied.set(&mut store, Holder::Server, value(5)),
            Err(AttachmentError::InvalidCopyPolicy)
        );
        assert_eq!(store.saved(), None);
    }
}

//! Narrow signing capability for the backbone listener/client.
//!
//! OBB/2 (`ADR 0016`) needs the bridge node identity to prove possession of the claimed node id
//! (Ed25519) and to derive the per-session X25519 secret. The engine owns the identity; the
//! backbone manager only gets this wrapper, which shares the identity behind an `Arc` and exposes
//! exactly those two operations. The seed is never returned, logged or serialized through this
//! type — `Debug` prints only the public node id.

use std::fmt;
use std::sync::Arc;

use openmesh_core::{Identity, NodeId, PublicIdentity};

/// Shared identity capability handed to [`super::BackboneManager`] before `Engine::new` takes the
/// engine's own copy of the identity.
#[derive(Clone)]
pub struct BackboneSigner {
    identity: Arc<Identity>,
}

impl BackboneSigner {
    /// Wrap a bridge identity. The caller keeps its own copy for the engine / page authoring.
    pub fn new(identity: Identity) -> Self {
        Self {
            identity: Arc::new(identity),
        }
    }

    /// The bridge node id (public, safe to log).
    pub fn node_id(&self) -> NodeId {
        self.identity.node_id()
    }

    /// The bridge public identity (public keys only, safe to log).
    pub fn public(&self) -> PublicIdentity {
        self.identity.public()
    }

    /// Sign an OBB/2 handshake transcript with the bridge Ed25519 key.
    pub(crate) fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.identity.sign(message)
    }
}

impl fmt::Debug for BackboneSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never debug-print key material.
        write!(f, "BackboneSigner({})", self.node_id())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_and_public_surface_expose_only_the_public_identity() {
        let identity = Identity::from_seed(&[7u8; 32]);
        let signer = BackboneSigner::new(identity.clone());
        assert_eq!(signer.node_id(), identity.node_id());
        assert_eq!(signer.public(), identity.public());
        let debug = format!("{signer:?}");
        assert!(debug.contains(&identity.node_id().to_hex()));
        // The seed's hex form must never appear in the debug representation.
        assert!(!debug.contains(&hex::encode(identity.seed())));
    }
}

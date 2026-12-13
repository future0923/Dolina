//! macOS account-bound approvals. The host authenticates the application
//! channel and obtains a dedicated random master key from its secure store.
//! Peer credentials alone do not authenticate another process of the same
//! account, attest a human decision, or establish the active console user.

use std::os::unix::net::UnixStream;

use nix::unistd::{geteuid, getpeereid, getuid};
use ring::{
    aead::{Aad, CHACHA20_POLY1305, LessSafeKey, NONCE_LEN, Nonce},
    hkdf::{HKDF_SHA256, Salt},
    rand::{SecureRandom, SystemRandom},
    signature::{Ed25519KeyPair, KeyPair},
};
use zeroize::Zeroizing;

use crate::{Error, Owner, Result, authority::local_actor};

// Fixed format: version, per-envelope KDF salt, nonce, encrypted seed, tag.
// No project name, account name, master key or plaintext seed in the envelope.
const VERSION: &[u8; 4] = b"PGS1";
const SALT_LEN: usize = 32;
const SEED_LEN: usize = 32;
const TAG_LEN: usize = 16;
const HEADER_LEN: usize = VERSION.len() + SALT_LEN + NONCE_LEN;
const ENVELOPE_LEN: usize = HEADER_LEN + SEED_LEN + TAG_LEN;

fn same_account(real: u32, effective: u32, peer: u32) -> Result<u32> {
    if real != effective || peer != effective || effective == u32::MAX {
        return Err(Error::Unauthorized);
    }
    Ok(effective)
}

fn account(peer: &UnixStream) -> Result<u32> {
    let (uid, _) = getpeereid(peer).map_err(|_| Error::Unauthorized)?;
    same_account(getuid().as_raw(), geteuid().as_raw(), uid.as_raw())
}

fn context(project: &str, uid: u32) -> Result<Aad<Vec<u8>>> {
    if project.trim().is_empty() || project.len() > 4096 {
        return Err(Error::Invalid("project identity"));
    }
    let mut aad = Vec::with_capacity(VERSION.len() + 4 + project.len());
    aad.extend_from_slice(VERSION);
    aad.extend_from_slice(&uid.to_be_bytes());
    aad.extend_from_slice(project.as_bytes());
    Ok(Aad::from(aad))
}

fn wrapping_key(master: &[u8; 32], salt: &[u8]) -> Result<LessSafeKey> {
    if master == &[0; 32] {
        return Err(Error::Unauthorized);
    }
    let prk = Salt::new(HKDF_SHA256, salt).extract(master);
    let key = prk
        .expand(
            &[b"peregrine/local-approver/ed25519/v1"],
            &CHACHA20_POLY1305,
        )
        .map_err(|_| Error::State)?;
    Ok(LessSafeKey::new(key.into()))
}

/// A private Ed25519 seed scoped to one project and OS account. No public
/// raw signing interface, serialization, cloning or diagnostic representation.
pub struct LocalSigner {
    project: String,
    uid: u32,
    actor: String,
    public: [u8; 32],
    seed: Zeroizing<[u8; SEED_LEN]>,
}

impl LocalSigner {
    /// Create an independent signer. Persist only the returned envelope, not
    /// the master key. Pin the public key through the trusted enrollment path.
    pub fn create(peer: &UnixStream, project: &str, master: &[u8; 32]) -> Result<(Self, Vec<u8>)> {
        let uid = account(peer)?;
        let aad = context(project, uid)?;
        let mut salt = [0; SALT_LEN];
        let mut nonce = [0; NONCE_LEN];
        let mut seed = Zeroizing::new([0; SEED_LEN]);
        let rng = SystemRandom::new();
        rng.fill(&mut salt).map_err(|_| Error::State)?;
        rng.fill(&mut nonce).map_err(|_| Error::State)?;
        rng.fill(&mut *seed).map_err(|_| Error::State)?;
        let mut wrapped = Zeroizing::new(*seed);
        let tag = wrapping_key(master, &salt)?
            .seal_in_place_separate_tag(Nonce::assume_unique_for_key(nonce), aad, &mut *wrapped)
            .map_err(|_| Error::State)?;
        let mut bytes = Vec::with_capacity(ENVELOPE_LEN);
        bytes.extend_from_slice(VERSION);
        bytes.extend_from_slice(&salt);
        bytes.extend_from_slice(&nonce);
        bytes.extend_from_slice(&*wrapped);
        bytes.extend_from_slice(tag.as_ref());
        Ok((Self::from_seed(project, uid, seed)?, bytes))
    }

    /// Re-authenticate the current account on every open. Failure does not
    /// implicitly replace the key or change enrollment/retirement records.
    pub fn open(
        peer: &UnixStream,
        project: &str,
        master: &[u8; 32],
        sealed: &[u8],
    ) -> Result<Self> {
        let uid = account(peer)?;
        Self::unseal(project, uid, master, sealed)
    }

    fn unseal(project: &str, uid: u32, master: &[u8; 32], sealed: &[u8]) -> Result<Self> {
        if sealed.len() != ENVELOPE_LEN || !sealed.starts_with(VERSION) {
            return Err(Error::Unauthorized);
        }
        let aad = context(project, uid)?;
        let (header, ciphertext) = sealed.split_at(HEADER_LEN);
        let (salt, nonce) = header[VERSION.len()..].split_at(SALT_LEN);
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| Error::Unauthorized)?;
        let mut scratch = Zeroizing::new([0; SEED_LEN + TAG_LEN]);
        scratch.copy_from_slice(ciphertext);
        let plaintext = wrapping_key(master, salt)?
            .open_in_place(nonce, aad, &mut *scratch)
            .map_err(|_| Error::Unauthorized)?;
        let mut seed = Zeroizing::new([0; SEED_LEN]);
        seed.copy_from_slice(plaintext);
        Self::from_seed(project, uid, seed)
    }

    fn from_seed(project: &str, uid: u32, seed: Zeroizing<[u8; SEED_LEN]>) -> Result<Self> {
        let key = Ed25519KeyPair::from_seed_unchecked(&*seed).map_err(|_| Error::State)?;
        let public: [u8; 32] = key
            .public_key()
            .as_ref()
            .try_into()
            .map_err(|_| Error::State)?;
        Ok(Self {
            project: project.into(),
            uid,
            actor: local_actor(uid, &public),
            public,
            seed,
        })
    }

    pub fn actor(&self) -> &str {
        &self.actor
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.public
    }

    pub(crate) fn verified_project(&self) -> Result<&str> {
        same_account(getuid().as_raw(), geteuid().as_raw(), self.uid)?;
        Ok(&self.project)
    }

    pub(crate) fn sign(&self, owner: &Owner, actor: &str, message: &[u8]) -> Result<[u8; 64]> {
        if self.verified_project()? != owner.project || self.actor != actor {
            return Err(Error::Unauthorized);
        }
        owner.key()?;
        let key = Ed25519KeyPair::from_seed_unchecked(&*self.seed).map_err(|_| Error::State)?;
        key.sign(message)
            .as_ref()
            .try_into()
            .map_err(|_| Error::State)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;
    use nix::sys::socket::{AddressFamily, SockFlag, SockType, socket};
    use ring::signature::{ED25519, UnparsedPublicKey};
    use sha2::{Digest, Sha256};
    use std::os::unix::net::UnixListener;

    const MASTER: [u8; 32] = [0x63; 32];
    const PROJECT: &str = "test-project";

    fn owner() -> Owner {
        Owner {
            project: PROJECT.into(),
            session: "s".into(),
            stage: "stage".into(),
            turn: "t".into(),
        }
    }

    #[test]
    fn local_enrollment_uses_only_the_signers_project_account_and_key() -> Result<()> {
        let (peer, _host) = UnixStream::pair()?;
        let (mut signer, _) = LocalSigner::create(&peer, PROJECT, &MASTER)?;
        let (other, _) = LocalSigner::create(&peer, PROJECT, &MASTER)?;
        let mut db = Store::memory()?;
        for (project, actor, public) in [
            (PROJECT, signer.actor(), other.public_key()),
            ("other", signer.actor(), signer.public_key()),
            (PROJECT, "macos-uid:invented", signer.public_key()),
        ] {
            assert!(matches!(
                db.pin_approver(project, actor, public),
                Err(Error::Unauthorized)
            ));
        }
        signer.uid ^= 1;
        assert!(matches!(
            db.pin_local_approver(&signer),
            Err(Error::Unauthorized)
        ));
        signer.uid ^= 1;
        db.pin_local_approver(&signer)?;
        let rows = db
            .db
            .prepare("SELECT project,actor,public_key FROM project_approvers")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<Vec<(String, String, [u8; 32])>>>()?;
        assert_eq!(
            rows,
            [(
                PROJECT.to_string(),
                signer.actor().to_owned(),
                signer.public_key()
            )]
        );
        // External identities still use the existing API and cannot alias a local key.
        db.pin_approver(PROJECT, "external-reviewer", other.public_key())?;
        assert!(matches!(
            db.pin_approver(PROJECT, "alias", signer.public_key()),
            Err(Error::Conflict)
        ));
        Ok(())
    }

    #[test]
    fn older_bindings_survive_reopen_but_mismatched_fingerprints_are_rejected() -> Result<()> {
        let (peer, _host) = UnixStream::pair()?;
        let (signer, sealed) = LocalSigner::create(&peer, PROJECT, &MASTER)?;
        let (other, _) = LocalSigner::create(&peer, PROJECT, &MASTER)?;
        let root = tempfile::tempdir()?;
        let path = root.path().join("approvers.sqlite");
        let db = Store::open(&path)?;
        // Simulate the old API which accepted arbitrary actor strings.
        for (project, public) in [
            (PROJECT, signer.public_key()),
            ("mismatch", other.public_key()),
        ] {
            db.db.execute(
                "INSERT INTO project_approvers(project,actor,public_key) VALUES(?1,?2,?3)",
                rusqlite::params![project, signer.actor(), public],
            )?;
        }
        drop(db);
        drop(signer);
        let mut db = Store::open(&path)?;
        let restored = LocalSigner::open(&peer, PROJECT, &MASTER, &sealed)?;
        db.pin_local_approver(&restored)?;
        let mut wrong = owner();
        wrong.project = "mismatch".into();
        let message = b"synthetic approval";
        let sig = other.sign(&owner(), other.actor(), message)?;
        assert!(matches!(
            crate::authority::accept(
                &db.db,
                &wrong,
                restored.actor(),
                uuid::Uuid::new_v4(),
                message,
                Some(&sig)
            ),
            Err(Error::Unauthorized)
        ));
        db.revoke_approver(PROJECT, restored.actor(), 5)?;
        assert!(matches!(
            db.pin_local_approver(&restored),
            Err(Error::Conflict)
        ));
        Ok(())
    }

    #[test]
    fn missing_peer_credentials_fail_closed() -> Result<()> {
        let socket = socket(
            AddressFamily::Unix,
            SockType::Stream,
            SockFlag::empty(),
            None,
        )
        .unwrap();
        let unconnected = UnixStream::from(socket);
        assert!(matches!(
            LocalSigner::create(&unconnected, PROJECT, &MASTER),
            Err(Error::Unauthorized)
        ));
        let (peer, _host) = UnixStream::pair()?;
        let (_, sealed) = LocalSigner::create(&peer, PROJECT, &MASTER)?;
        assert!(matches!(
            LocalSigner::open(&unconnected, PROJECT, &MASTER, &sealed),
            Err(Error::Unauthorized)
        ));
        Ok(())
    }

    #[test]
    fn reconnect_preserves_identity_and_signatures_without_persisting_plaintext() -> Result<()> {
        let (peer, _host) = UnixStream::pair()?;
        let (signer, sealed) = LocalSigner::create(&peer, PROJECT, &MASTER)?;
        let public = signer.public_key();
        let actor = signer.actor().to_owned();
        assert_eq!(
            actor,
            format!(
                "macos-uid:{}:ed25519-sha256:{:x}",
                getuid().as_raw(),
                Sha256::digest(public)
            )
        );
        assert_eq!(sealed.len(), ENVELOPE_LEN);
        assert!(
            !sealed
                .windows(SEED_LEN)
                .any(|w| w == signer.seed.as_slice() || w == MASTER)
        );
        let sig = signer.sign(&owner(), &actor, b"approved")?;
        drop(signer);
        let root = tempfile::tempdir_in("/tmp")?;
        let listener = UnixListener::bind(root.path().join("approver.sock"))?;
        let _client = UnixStream::connect(root.path().join("approver.sock"))?;
        let (new_peer, _) = listener.accept()?;
        let restored = LocalSigner::open(&new_peer, PROJECT, &MASTER, &sealed)?;
        assert_eq!(restored.actor(), actor);
        assert_eq!(restored.public_key(), public);
        assert_eq!(restored.sign(&owner(), &actor, b"approved")?, sig);
        assert!(
            UnparsedPublicKey::new(&ED25519, public)
                .verify(b"approved", &sig)
                .is_ok()
        );
        assert!(
            UnparsedPublicKey::new(&ED25519, public)
                .verify(b"modified", &sig)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn every_envelope_byte_is_bound_to_project_account_and_key() -> Result<()> {
        let (peer, _host) = UnixStream::pair()?;
        let (signer, sealed) = LocalSigner::create(&peer, PROJECT, &MASTER)?;
        let rejected = |data: &[u8]| {
            matches!(
                LocalSigner::open(&peer, PROJECT, &MASTER, data),
                Err(Error::Unauthorized)
            )
        };
        for n in 0..sealed.len() {
            let mut modified = sealed.clone();
            modified[n] ^= 1;
            assert!(rejected(&modified));
            assert!(rejected(&sealed[..n]));
        }
        let mut longer = sealed.clone();
        longer.push(0);
        assert!(rejected(&longer));
        assert!(LocalSigner::open(&peer, "other", &MASTER, &sealed).is_err());
        assert!(LocalSigner::open(&peer, PROJECT, &[0x62; 32], &sealed).is_err());
        assert!(LocalSigner::unseal(PROJECT, signer.uid ^ 1, &MASTER, &sealed).is_err());
        assert!(LocalSigner::create(&peer, PROJECT, &[0; 32]).is_err());
        assert!(LocalSigner::create(&peer, "  ", &MASTER).is_err());
        assert!(LocalSigner::create(&peer, &"x".repeat(4097), &MASTER).is_err());
        Ok(())
    }

    #[test]
    fn same_user_has_distinct_keys_and_cross_authority_signing_fails() -> Result<()> {
        let (peer, _host) = UnixStream::pair()?;
        let (mut signer, first) = LocalSigner::create(&peer, PROJECT, &MASTER)?;
        let (other, second) = LocalSigner::create(&peer, PROJECT, &MASTER)?;
        assert_ne!(first, second);
        assert_ne!(signer.public_key(), other.public_key());
        assert_ne!(signer.actor(), other.actor());
        assert!(signer.sign(&owner(), other.actor(), b"m").is_err());
        let mut wrong = owner();
        wrong.project.push('x');
        assert!(signer.sign(&wrong, signer.actor(), b"m").is_err());
        wrong = owner();
        wrong.session.clear();
        assert!(signer.sign(&wrong, signer.actor(), b"m").is_err());
        signer.uid ^= 1;
        assert!(signer.sign(&owner(), signer.actor(), b"m").is_err());
        assert!(same_account(100, 200, 200).is_err());
        assert!(same_account(100, 100, 200).is_err());
        assert!(same_account(u32::MAX, u32::MAX, u32::MAX).is_err());
        Ok(())
    }
}

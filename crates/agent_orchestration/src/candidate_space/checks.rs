//! A sandbox launch requires a separate, single-use approval. Its evidence
//! travels with the case, including on platforms that cannot rerun the check.
use super::*;

#[derive(Serialize, Deserialize, Clone)]
pub struct CheckApproval {
    pub id: Uuid,
    pub actor: String,
    pub expires_ms: u64,
    pub manifest: [u8; 32],
    pub material: [u8; 32],
}

#[derive(Serialize, Deserialize)]
pub struct CheckEvidence {
    pub approval: CheckApproval,
    /// None means launch authorized, outcome unknown. Never replay on open.
    pub passed: Option<bool>,
}

impl CheckApproval {
    pub fn signing_bytes(&self, owner: &Owner, id: Uuid) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(
            "peregrine/check/v1",
            owner,
            id,
            self,
        ))?)
    }
}

type TrustedCheck<'a> = Box<dyn FnOnce(&Path) -> Result<bool> + 'a>;
pub(super) enum Review<'a> {
    Trusted(TrustedCheck<'a>),
    #[cfg(target_os = "macos")]
    Python(CheckPermission<'a>, &'a dyn Fn() -> u64),
}

impl Case {
    pub(super) fn verify_check(&self, db: &Connection, owner: &Owner) -> Result<()> {
        let Some(e) = &self.status.check else {
            return Ok(());
        };
        if e.passed != Some(true) {
            return Err(Error::Unauthorized);
        }
        let a = &e.approval;
        authority::check(
            db,
            owner,
            &a.actor,
            a.id,
            &a.signing_bytes(owner, self.status.id)?,
        )
    }
}

#[cfg(target_os = "macos")]
pub use mac::{CheckPermission, CheckRequest};

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use crate::{LocalSigner, PythonCheck};

    /// Host-created request for one fixed recipe and one staged result.
    pub struct CheckRequest<'a> {
        owner: Owner,
        case: Uuid,
        check: &'a PythonCheck,
        manifest: [u8; 32],
        material: [u8; 32],
    }

    #[derive(Clone)]
    pub struct CheckPermission<'a> {
        pub(in crate::candidate_space) check: &'a PythonCheck,
        approval: CheckApproval,
        signature: [u8; 64],
    }

    impl CheckPermission<'_> {
        pub fn approval(&self) -> &CheckApproval {
            &self.approval
        }
    }

    impl Material {
        fn fingerprint(&self, check: &PythonCheck) -> Result<[u8; 32]> {
            if self.editable.contains(check.script())
                || !check
                    .paths()
                    .iter()
                    .all(|path| self.edited.contains_key(path))
                || self.base.get(check.script()) != self.edited.get(check.script())
            {
                return Err(Error::Unauthorized);
            }
            // Cover all reviewed bytes and modes, even inputs hidden from Python.
            Ok(Sha256::digest(serde_json::to_vec(&(&self.base, &self.edited))?).into())
        }
    }

    impl CandidateSpace {
        pub fn python_request<'a>(
            &self,
            store: &Store,
            owner: &Owner,
            files: &ProjectFiles,
            ctx: &Context,
            id: Uuid,
            check: &'a PythonCheck,
        ) -> Result<CheckRequest<'a>> {
            let case = self.get(store, owner, id)?;
            if !matches!(
                case.status.state,
                CaseState::Preparing | CaseState::Staged | CaseState::Verified
            ) {
                return Err(Error::State);
            }
            case.authorize(&store.db, owner, ctx)?;
            let m = case.material(&store.db, owner, files)?;
            Ok(CheckRequest {
                owner: owner.clone(),
                case: id,
                check,
                manifest: check.manifest()?,
                material: m.fingerprint(check)?,
            })
        }

        /// No subprocess executes inside a database transaction. After the first
        /// admitted check this case can only be verified via a signed check.
        #[allow(clippy::too_many_arguments)]
        pub fn review_python(
            &self,
            store: &mut Store,
            owner: &Owner,
            files: &ProjectFiles,
            ctx: &Context,
            id: Uuid,
            permit: CheckPermission<'_>,
            now: impl Fn() -> u64,
        ) -> Result<PatchReview> {
            self.review_with(store, owner, files, ctx, id, Review::Python(permit, &now))
        }
    }

    impl LocalSigner {
        /// Call only after confirming the exact script, input list and candidate.
        pub fn sign_check<'a>(
            &self,
            req: CheckRequest<'a>,
            expires_ms: u64,
        ) -> Result<CheckPermission<'a>> {
            let approval = CheckApproval {
                id: Uuid::new_v4(),
                actor: self.actor().to_owned(),
                expires_ms,
                manifest: req.manifest,
                material: req.material,
            };
            let signature = self.sign(
                &req.owner,
                &approval.actor,
                &approval.signing_bytes(&req.owner, req.case)?,
            )?;
            Ok(CheckPermission {
                check: req.check,
                approval,
                signature,
            })
        }

        pub fn sign_patch(
            &self,
            owner: &Owner,
            case: Uuid,
            approval: PatchApproval,
        ) -> Result<PatchPermission> {
            let signature = self.sign(
                owner,
                &approval.actor,
                &approval.signing_bytes(owner, case)?,
            )?;
            Ok(approval.with_signature(&signature))
        }
    }

    impl Case {
        pub(in crate::candidate_space) fn admit_check(
            &mut self,
            store: &mut Store,
            owner: &Owner,
            ctx: &Context,
            m: &Material,
            permit: &CheckPermission<'_>,
            now: &dyn Fn() -> u64,
        ) -> Result<(u64, Instant)> {
            let a = &permit.approval;
            if m.fingerprint(permit.check)? != a.material || permit.check.manifest()? != a.manifest
            {
                return Err(Error::Unauthorized);
            }
            let checked = now();
            let waiting = Instant::now();
            let tx = store
                .db
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            self.authorize(&tx, owner, ctx)?;
            self.observed_ms = self
                .observed_ms
                .max(load(&tx, owner, self.status.run)?.last_ms)
                .max(checked.saturating_add(waiting.elapsed().as_millis() as u64));
            if self.observed_ms >= a.expires_ms {
                self.save(&tx)?;
                tx.commit()?;
                return Err(Error::Unauthorized);
            }
            authority::accept(
                &tx,
                owner,
                &a.actor,
                a.id,
                &a.signing_bytes(owner, self.status.id)?,
                Some(&permit.signature),
            )?;
            self.status.state = CaseState::Staged;
            self.status.digest = None;
            self.review = None;
            self.status.check = Some(CheckEvidence {
                approval: a.clone(),
                passed: None,
            });
            self.save(&tx)?;
            tx.commit()?;
            Ok((checked, waiting))
        }
    }
}

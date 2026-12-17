//! Workspace v1 stores the logical layout and restart evidence, never live handles.
use anyhow::{Context, Result, ensure};
#[cfg(feature = "server")]
use laztty_session::PaneId;
use laztty_session::{MuxSnapshot, PaneKind};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

#[cfg(test)]
mod tests;

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workspace {
    pub schema_version: u32,
    pub workspace_id: String,
    pub name: String,
    pub owner_sid: String,
    pub build_id: String,
    pub saved_generation: u64,
    pub last_run_epoch: u64,
    pub shutdown_state: ShutdownState,
    pub layout: Option<MuxSnapshot<PaneData>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShutdownState {
    Running,
    Clean,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaneData {
    pub pane_epoch: u64,
    pub observed_dir: Option<PathBuf>,
    pub resume: Option<Resume>,
    pub last_attempt: Option<Attempt>,
}

impl Default for PaneData {
    fn default() -> Self {
        Self {
            pane_epoch: 1,
            observed_dir: None,
            resume: None,
            last_attempt: None,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resume {
    pub record_id: String,
    // Older records always require confirmation. Omitting true preserves
    // their exact canonical JSON, including the generation checksum.
    #[serde(
        default = "default_confirm",
        skip_serializing_if = "is_default_confirm"
    )]
    pub confirm: bool,
    pub argv: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub cwd_source: CwdSource,
    pub owner_kind: OwnerKind,
    /// Unix time in milliseconds. Never used to infer that a child has exited.
    pub reported_at: u64,
    pub exit_state: ExitState,
    pub verification_summary: VerificationSummary,
}

fn default_confirm() -> bool {
    true
}

fn is_default_confirm(confirm: &bool) -> bool {
    *confirm
}

impl std::fmt::Debug for Resume {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resume")
            .field("record_id", &self.record_id)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CwdSource {
    Reported,
    Owner,
    Default,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OwnerKind {
    Root,
    Job,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExitState {
    Running,
    ExitPending,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerificationSummary {
    pub image: PathBuf,
    pub relationship: Relationship,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Relationship {
    Root,
    DirectShellChild,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attempt {
    pub record_id: String,
    pub run_epoch: u64,
    pub outcome: Outcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Claimed,
    Failed,
    Skipped,
}

#[derive(Clone, Debug)]
#[cfg(feature = "server")]
pub struct Claim {
    pub workspace_id: String,
    pub run_epoch: u64,
    pub pane_id: PaneId,
    pub pane_epoch: u64,
    pub record_id: String,
    pub expected_revision: u64,
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 32
        && data_encoding::HEXLOWER
            .decode_mut(id.as_bytes(), &mut [0; 16])
            .is_ok()
}

fn absolute(path: &Path) -> bool {
    path.is_absolute() && !path.as_os_str().as_encoded_bytes().contains(&0)
}

impl Resume {
    fn validate(&self) -> Result<()> {
        ensure!(
            (1..=64).contains(&self.argv.len())
                && !self.argv[0].is_empty()
                && self.argv.iter().all(|arg| !arg.contains('\0')),
            "invalid resume arguments"
        );
        ensure!(
            match self.cwd_source {
                CwdSource::Default => self.cwd.is_none(),
                CwdSource::Reported | CwdSource::Owner => self.cwd.as_deref().is_some_and(absolute),
            },
            "invalid resume directory"
        );
        ensure!(
            absolute(&self.verification_summary.image)
                && (self.owner_kind == OwnerKind::Root)
                    == (self.verification_summary.relationship == Relationship::Root),
            "invalid resume owner"
        );
        Ok(())
    }
}

impl Workspace {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.schema_version == SCHEMA_VERSION,
            "unsupported workspace version"
        );
        ensure!(valid_id(&self.workspace_id), "invalid workspace ID");
        ensure!(
            !self.name.trim().is_empty() && !self.name.chars().any(char::is_control),
            "invalid workspace name"
        );
        ensure!(
            !self.owner_sid.is_empty() && !self.build_id.is_empty(),
            "missing workspace identity"
        );
        ensure!(
            (1..u64::MAX).contains(&self.saved_generation)
                && (1..u64::MAX).contains(&self.last_run_epoch),
            "invalid workspace generation"
        );
        if self.shutdown_state == ShutdownState::Deleted {
            ensure!(self.layout.is_none(), "deleted workspace retains layout");
            return Ok(());
        }

        let layout = self.layout.as_ref().context("missing workspace layout")?;
        layout.clone().validate()?;
        let mut records = BTreeSet::new();
        for pane in &layout.panes {
            let data = &pane.data;
            ensure!(
                (1..u64::MAX).contains(&data.pane_epoch),
                "invalid pane epoch"
            );
            ensure!(
                absolute(&pane.start_dir) && data.observed_dir.as_deref().is_none_or(absolute),
                "invalid pane directory"
            );
            if pane.kind == PaneKind::SshPlaceholder {
                ensure!(
                    data.observed_dir.is_none()
                        && data.resume.is_none()
                        && data.last_attempt.is_none(),
                    "SSH placeholder retains local state"
                );
            }
            if let Some(attempt) = &data.last_attempt {
                ensure!(
                    (1..=self.last_run_epoch).contains(&attempt.run_epoch),
                    "invalid attempt epoch"
                );
                ensure!(
                    valid_id(&attempt.record_id) && records.insert(&attempt.record_id),
                    "invalid or repeated attempt ID"
                );
            }
            if let Some(resume) = &data.resume {
                ensure!(
                    valid_id(&resume.record_id) && records.insert(&resume.record_id),
                    "invalid or repeated resume ID"
                );
                resume.validate()?;
            }
        }
        Ok(())
    }

    /// Apply to a private copy. The writer advances saved_generation and must
    /// commit the copy before handing the candidate to any launcher.
    #[cfg(test)]
    #[cfg(feature = "server")]
    pub fn claim(&mut self, expected: Claim) -> Result<Resume> {
        self.decide(expected, Outcome::Claimed)
    }

    #[cfg(feature = "server")]
    pub(super) fn decide(&mut self, expected: Claim, outcome: Outcome) -> Result<Resume> {
        self.validate()?;
        ensure!(
            self.shutdown_state == ShutdownState::Running
                && self.workspace_id == expected.workspace_id
                && self.last_run_epoch == expected.run_epoch
                && self.saved_generation == expected.expected_revision,
            "stale workspace claim"
        );
        let data = self
            .layout
            .as_mut()
            .and_then(|layout| {
                layout
                    .panes
                    .iter_mut()
                    .find(|pane| pane.id == expected.pane_id)
            })
            .map(|pane| &mut pane.data)
            .context("missing claim pane")?;
        ensure!(data.pane_epoch == expected.pane_epoch, "stale pane claim");
        let resume = data
            .resume
            .take_if(|resume| resume.record_id == expected.record_id)
            .context("missing or stale resume record")?;
        data.last_attempt = Some(Attempt {
            record_id: expected.record_id,
            run_epoch: expected.run_epoch,
            outcome,
        });
        Ok(resume)
    }
}

use super::{Access, Attachment, Reply, Request, Scope, Server, launch::Geometry, wire};
use anyhow::{Context, Result, ensure};

#[derive(Default, Clone, Copy)]
pub(super) struct RecoveryFeatures {
    pub(super) workspace: bool,
    pub(super) program: bool,
}

impl RecoveryFeatures {
    pub(super) fn negotiate(
        scope: Scope,
        access: Access,
        storage: bool,
        workspace: bool,
        program: bool,
        features: &mut Vec<String>,
    ) -> Self {
        let local = workspace && scope == Scope::Logon && access == Access::Owner;
        if local && !storage {
            features.push(wire::FEATURE_STORAGE_UNAVAILABLE.into());
        }
        let workspace = local && storage;
        let program = workspace && program;
        if workspace {
            features.push(wire::FEATURE_WORKSPACE_RECOVERY.into());
        }
        if program {
            features.push(wire::FEATURE_PROGRAM_RESUME.into());
        }
        Self { workspace, program }
    }

    pub(super) fn check(self, request: &Request) -> Result<()> {
        match request {
            Request::Create { launch, .. }
            | Request::CreateAuto { launch }
            | Request::Recover { launch, .. } => {
                ensure!(
                    !launch.program_resume || self.program,
                    "program-resume-v1 requires local workspace storage and a compatible client"
                );
            }
            Request::Command { command, .. } | Request::PaneCommand { command, .. }
                if command.is_program_resume() =>
            {
                anyhow::bail!("discarding a program requires a session window")
            }
            _ => {}
        }
        Ok(())
    }
}

impl Server {
    pub(super) fn recovery_request(
        &self,
        attachment: &mut Option<Attachment>,
        request: Request,
    ) -> Result<Reply> {
        let store = self
            .store
            .as_ref()
            .context("workspace storage unavailable")?;
        match request {
            Request::ListRecoverable => Ok(Reply::Recoverable(store.list_saved()?)),
            Request::Recover { target, launch } => {
                ensure!(
                    launch.argv.is_empty() && launch.ssh_host.is_none(),
                    "recovery accepts only the current default shell"
                );
                ensure!(
                    launch
                        .default_command
                        .first()
                        .is_some_and(|exe| !exe.trim().is_empty())
                        && !launch.default_command.iter().any(|arg| arg.contains('\0')),
                    "invalid recovery shell"
                );
                Geometry::new(launch.grid, launch.cell_px)?;
                *attachment = Some(self.open_session(
                    super::NewName::Explicit(target.name.clone()),
                    launch,
                    |_| {
                        let (layout, writer) = store.recover_session(&target)?;
                        Ok((Some(layout), Some(writer)))
                    },
                    true,
                )?);
                Ok(Reply::Ok)
            }
            Request::Discard { target } => {
                let key = self.reserve(super::NewName::Explicit(target.name.clone()))?;
                let result = store.discard(&target);
                self.remove(&key);
                result?;
                Ok(Reply::Ok)
            }
            _ => unreachable!("only recovery requests are dispatched here"),
        }
    }
}

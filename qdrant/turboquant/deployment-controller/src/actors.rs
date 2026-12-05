//! Detached invocation-owned workload actors and exact closure checks.
use crate::{
    NativeResult, records, state,
    transport::{Container, Lab, PROJECT, identifier},
    workflow::wait,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{fs, io::Write};
pub(crate) struct Actor {
    case: String,
    role: String,
    name: String,
    token: String,
    row: Option<Container>,
    intent: bool,
}
impl Actor {
    pub(crate) fn new(case: &str, role: &str) -> NativeResult<Self> {
        let token =
            format!("{:x}", Sha256::digest(state::unique_name()?.as_bytes()))[..32].to_owned();
        Ok(Self {
            case: case.into(),
            role: role.into(),
            name: format!("{PROJECT}-{case}-{role}"),
            token,
            row: None,
            intent: false,
        })
    }
    pub(crate) fn start(&mut self, lab: &Lab, command: &[&str]) -> NativeResult<()> {
        records::save(
            &lab.root
                .join(format!("results/{}-{}-launch.json", self.case, self.role)),
            &json!({"name":self.name,"token":self.token,"service":self.role}),
        )?;
        self.intent = true;
        let mut arguments = vec![
            "run".into(),
            "--detach".into(),
            "--no-deps".into(),
            "--name".into(),
            self.name.clone(),
            "--label".into(),
            format!("lab.qdrant.invocation={}", self.token),
            "-e".into(),
            format!("FAULT_CASE={}", self.case),
            self.role.clone(),
        ];
        arguments.extend(command.iter().map(|value| value.to_string()));
        let output = lab.compose(&arguments, 120)?;
        let id = output.trim();
        if !identifier(id) {
            return Err("Ambiguous workload launch response".into());
        }
        let row = lab.inspect_id(id, Some(&self.role))?;
        let live = row.running;
        if row.token != self.token {
            return Err("Workload invocation token differs".into());
        }
        self.row = Some(row);
        if command.is_empty() && !live {
            return Err("Live workload exited at launch".into());
        }
        Ok(())
    }
    pub(crate) fn alive(&self, lab: &Lab) -> NativeResult<()> {
        let original = self
            .row
            .as_ref()
            .ok_or("Workload lacks a sealed identity")?;
        let current = lab.inspect_id(&original.id, Some(&self.role))?;
        original.unchanged(&current, true)?;
        if !current.running {
            return Err("Workload exited before native recovery".into());
        }
        Ok(())
    }
    pub(crate) fn finish(&self, lab: &Lab, seconds: u64) -> NativeResult<()> {
        let original = self
            .row
            .as_ref()
            .ok_or("Workload lacks a sealed identity")?;
        wait(lab, "workload exit after stop marker", seconds, || {
            let row = lab.inspect_id(&original.id, Some(&self.role))?;
            original.unchanged(&row, true)?;
            Ok((!row.running).then_some(row))
        })
        .and_then(|row| {
            if row.exit_code == 0 {
                Ok(())
            } else {
                Err("Workload exited with a failure".into())
            }
        })
    }
    pub(crate) fn stop(&self, lab: &Lab) -> NativeResult<()> {
        if !self.intent {
            return Ok(());
        }
        let row = if let Some(row) = &self.row {
            lab.inspect_id(&row.id, Some(&self.role))?
        } else {
            let ids = lab.docker(
                &[
                    "ps".into(),
                    "-aq".into(),
                    "--no-trunc".into(),
                    "--filter".into(),
                    format!("name=^{}$", self.name),
                ],
                30,
            )?;
            let ids: Vec<_> = ids.split_whitespace().collect();
            if ids.len() != 1 {
                return Err(
                    "Unresolved workload launch; absence is not proof of no effects".into(),
                );
            }
            lab.inspect_id(ids[0], Some(&self.role))?
        };
        if row.token != self.token {
            return Err("Foreign workload invocation".into());
        }
        if let Some(original) = &self.row {
            original.unchanged(&row, true)?;
        }
        if row.running {
            lab.bound()?;
            lab.docker(
                &[
                    "stop".into(),
                    "--timeout".into(),
                    "5".into(),
                    row.id.clone(),
                ],
                35,
            )?;
        }
        let stopped = lab.inspect_id(&row.id, Some(&self.role))?;
        row.unchanged(&stopped, true)?;
        if stopped.running {
            return Err("Owned workload remains running".into());
        }
        let output = lab.docker(&["logs".into(), row.id], 30)?;
        let path = lab
            .root
            .join(format!("results/{}-{}.log", self.case, self.role));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        file.write_all(output.as_bytes())?;
        file.sync_all()?;
        Ok(())
    }
}

pub(crate) fn stop_marker(lab: &Lab, case: &str) -> NativeResult<()> {
    let path = lab.root.join(format!("results/stop-{case}"));
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)?
                .sync_all()?;
            Ok(())
        }
        _ => Err("Unowned stop marker".into()),
    }
}

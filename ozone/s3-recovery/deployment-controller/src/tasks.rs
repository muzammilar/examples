use crate::deployment::{IMAGE, Lab};
use crate::process::success;
use crate::{Result, state};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
impl Lab {
    /// Even a read-only image probe creates a daemon-side actor. Keep its launch
    /// and immutable ID recoverable if the local Docker client is interrupted.
    pub(crate) fn image_source(&self, image: &str) -> Result<String> {
        let digest = image.strip_prefix("sha256:").ok_or("Immutable image ID")?;
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("Invalid immutable source-probe image ID".into());
        }
        let path = {
            let _task_guard = self
                .task_lock
                .lock()
                .map_err(|_| "Task ownership lock poisoned")?;
            let name = format!("{}-source-{}", self.project, state::unique_name()?);
            if !self.absent("container", &name)? {
                return Err("Source-probe task name collision".into());
            }
            let directory = self.results.join("native-tasks");
            state::real_tree(&directory, true)?;
            fs::create_dir_all(&directory)?;
            let path = directory.join(format!("{}.json", state::unique_name()?));
            let mut task = json!({"state":"launching","name":name,"role":"source-check","args":["source"],"image":image,"at_ns":state::now()?,"checkout_root":self.root,"docker_endpoint":self.endpoint});
            state::write_json_once(&path, &task)?;
            let project_label = format!("com.docker.compose.project={}", self.project);
            let id = success(
                self.docker(
                    &[
                        "run",
                        "--detach",
                        "--name",
                        &name,
                        "--network",
                        "none",
                        "--pull",
                        "never",
                        "--label",
                        &project_label,
                        "--label",
                        "com.docker.compose.service=source-check",
                        image,
                        "source",
                    ],
                    30,
                )?,
                "launch managed source probe",
            )?;
            let inspected = self.inspect("container", &id)?;
            validate_task(self, &task, &inspected)?;
            task["id"] = id.into();
            task["state"] = "running".into();
            state::replace_file(&path, &serde_json::to_vec_pretty(&task)?)?;
            path
        };
        self.finish(&path, 30)
    }
    pub fn admin(&self, args: &[&str]) -> Result<String> {
        let mut a = vec!["ozone"];
        a.extend(args);
        self.tool("admin", &a, 120)
    }
    pub fn workload(&self, args: &[&str]) -> Result<String> {
        self.tool("verifier", args, 300)
    }
    pub fn tool(&self, role: &str, args: &[&str], limit: u64) -> Result<String> {
        let name = format!("{}-{}-{}", self.project, role, state::unique_name()?);
        let task = self.launch(&name, role, args)?;
        self.finish(&task, limit)
    }
    pub fn launch(&self, name: &str, role: &str, args: &[&str]) -> Result<PathBuf> {
        let _task_guard = self
            .task_lock
            .lock()
            .map_err(|_| "Task ownership lock poisoned")?;
        if !self.absent("container", name)? {
            return Err("Task name collision".into());
        }
        let directory = self.results.join("native-tasks");
        state::real_tree(&directory, true)?;
        fs::create_dir_all(&directory)?;
        let path = directory.join(format!("{}.json", state::unique_name()?));
        let image = if role == "admin" {
            IMAGE.to_owned()
        } else {
            let owner: Value = state::read_json(&self.results.join("native-ownership.json"))?;
            owner["workload_image"]
                .as_str()
                .ok_or("Missing sealed workload image")?
                .to_owned()
        };
        let task = json!({"state":"launching","name":name,"role":role,"args":args,"image":image,"at_ns":state::now()?,"checkout_root":self.root,"docker_endpoint":self.endpoint});
        state::write_json_once(&path, &task)?;
        let mut a = vec!["run", "--detach", "--no-deps", "--name", name, role];
        a.extend(args);
        let id = self.compose(&a, 90)?;
        let inspected = self.inspect("container", &id)?;
        validate_task(self, &task, &inspected)?;
        let mut task = task;
        task["id"] = id.into();
        task["state"] = "running".into();
        state::replace_file(&path, &serde_json::to_vec_pretty(&task)?)?;
        Ok(path)
    }
    pub fn finish(&self, path: &Path, seconds: u64) -> Result<String> {
        let mut task: Value = state::read_json(path)?;
        validate_task_context(self, &task)?;
        if task["state"] == "removing" {
            let captured: Value = state::read_json(&path.with_extension("inspect"))?;
            validate_task(self, &task, &captured)?;
            state::regular(&path.with_extension("stdout"))?;
            state::regular(&path.with_extension("stderr"))?;
            let id = task["id"].as_str().ok_or("Missing task ID")?;
            if self.absent("container", id)? {
                task["state"] = "complete".into();
                state::replace_file(path, &serde_json::to_vec_pretty(&task)?)?;
            }
        }
        if task["state"] == "complete" {
            let inspected: Value = state::read_json(&path.with_extension("inspect"))?;
            if inspected["State"]["ExitCode"] != 0 || inspected["State"]["OOMKilled"] != false {
                return Err("Previously completed task failed; retained outcome unchanged".into());
            }
            return Ok(fs::read_to_string(path.with_extension("stdout"))?);
        }
        let id = task["id"]
            .as_str()
            .ok_or("Ambiguous task launch has no immutable ID; inspect rather than adopt")?
            .to_owned();
        let until = std::time::Instant::now() + Duration::from_secs(seconds);
        let inspected = loop {
            self.runner.check()?;
            let v = self.inspect("container", &id)?;
            validate_task(self, &task, &v)?;
            if !v["State"]["Running"]
                .as_bool()
                .ok_or("native running state")?
            {
                break v;
            }
            if std::time::Instant::now() >= until {
                return Err(format!(
                    "Task {id} timed out; effects ambiguous, task and witnesses retained"
                )
                .into());
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let logs = self.docker(&["logs", &id], 30)?;
        if !logs.status.success() {
            return Err("Could not capture task logs; preserve native container".into());
        }
        state::write_once(&path.with_extension("stdout"), &logs.stdout)?;
        state::write_once(&path.with_extension("stderr"), &logs.stderr)?;
        state::write_json_once(&path.with_extension("inspect"), &inspected)?;
        let output = String::from_utf8(logs.stdout)?;
        let _task_guard = self
            .task_lock
            .lock()
            .map_err(|_| "Task ownership lock poisoned")?;
        task["state"] = "removing".into();
        state::replace_file(path, &serde_json::to_vec_pretty(&task)?)?;
        success(
            self.docker(&["container", "rm", &id], 30)?,
            "remove completed task",
        )?;
        task["state"] = "complete".into();
        state::replace_file(path, &serde_json::to_vec_pretty(&task)?)?;
        if inspected["State"]["ExitCode"] != 0 || inspected["State"]["OOMKilled"] != false {
            return Err(format!("Task failed; evidence {}", path.display()).into());
        }
        Ok(output.trim().into())
    }
}

pub fn task_files(results: &Path) -> Result<Vec<PathBuf>> {
    let dir = results.join("native-tasks");
    if !dir.exists() {
        return Ok(vec![]);
    }
    state::real_tree(&dir, false)?;
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let p = entry?.path();
        state::regular(&p)?;
        if p.extension().is_some_and(|s| s == "json") {
            files.push(p);
        }
    }
    Ok(files)
}

pub(crate) fn validate_task(lab: &Lab, task: &Value, v: &Value) -> Result<()> {
    validate_task_context(lab, task)?;
    if v["Name"] != format!("/{}", task["name"].as_str().ok_or("task name")?)
        || v["Config"]["Labels"]["com.docker.compose.project"] != lab.project
        || v["Config"]["Labels"]["com.docker.compose.service"] != task["role"]
        || v["Config"]["Cmd"] != task["args"]
        || task.get("id").is_some_and(|id| v["Id"] != *id)
    {
        return Err("Task native identity differs from its launch receipt".into());
    }
    if task["role"] != "admin" && v["Image"] != task["image"] {
        return Err("Task image differs from sealed immutable image".into());
    }
    if task["role"] == "admin" && v["Config"]["Image"] != IMAGE {
        return Err("Admin image mismatch".into());
    }
    Ok(())
}

fn validate_task_context(lab: &Lab, task: &Value) -> Result<()> {
    if task["checkout_root"] != lab.root.to_str().ok_or("root")?
        || task["docker_endpoint"] != lab.endpoint
    {
        return Err("Task belongs to a different checkout or Docker endpoint".into());
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_probe_is_receipted_before_launch_and_removed_by_exact_id() -> Result<()> {
        let root = state::test_directory("source-probe")?;
        let id = "a".repeat(64);
        let image = format!("sha256:{}", "b".repeat(64));
        state::write_json_once(
            &root.join("inspected.json"),
            &json!([{
                "Id":id,"Name":"/PROBE_NAME","Image":image,
                "Config":{"Cmd":["source"],"Labels":{"com.docker.compose.project":"fixture","com.docker.compose.service":"source-check"}},
                "State":{"Running":false,"ExitCode":0,"OOMKilled":false}
            }]),
        )?;
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> calls
case "$1 $2" in
 'container ls') exit 0 ;;
 'run --detach')
  for value; do case "$value" in fixture-source-*) echo "$value" > name;; esac; done
  set -- results/native-tasks/*.json
  test -f "$1" || exit 91
  echo '{id}' ;;
 'container inspect') sed "s/PROBE_NAME/$(cat name)/" inspected.json ;;
 'logs {id}') printf 'source-proof\n' ;;
 'container rm') test "$3" = '{id}' || exit 92; touch removed ;;
 *) exit 93 ;;
esac
"#
        );
        let lab = Lab::fixture(root.clone(), &script)?;
        assert_eq!(lab.image_source(&image)?, "source-proof");
        assert!(root.join("removed").exists());
        let paths = task_files(&lab.results)?;
        assert_eq!(paths.len(), 1);
        let receipt: Value = state::read_json(&paths[0])?;
        assert_eq!(receipt["state"], "complete");
        assert_eq!(receipt["id"], id);
        assert_eq!(receipt["image"], image);
        assert_eq!(
            fs::read_to_string(paths[0].with_extension("stdout"))?,
            "source-proof\n"
        );
        let calls = fs::read_to_string(root.join("calls"))?;
        assert!(
            calls
                .contains("--network none --pull never --label com.docker.compose.project=fixture")
        );
        assert!(!calls.contains("--rm"));
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn ambiguous_source_probe_launch_retains_original_intent_without_adoption() -> Result<()> {
        let root = state::test_directory("source-probe-ambiguous")?;
        let lab = Lab::fixture(
            root.clone(),
            "#!/bin/sh\ncase \"$1 $2\" in\n 'container ls') exit 0;;\n 'run --detach') set -- results/native-tasks/*.json; test -f \"$1\" || exit 91; touch daemon-launch; exit 70;;\n *) touch unexpected; exit 92;;\nesac\n",
        )?;
        assert!(
            lab.image_source(&format!("sha256:{}", "b".repeat(64)))
                .is_err()
        );
        let paths = task_files(&lab.results)?;
        assert_eq!(paths.len(), 1);
        let before = fs::read(&paths[0])?;
        let receipt: Value = serde_json::from_slice(&before)?;
        assert_eq!(receipt["state"], "launching");
        assert!(receipt.get("id").is_none());
        assert!(crate::diagnostics::finish_tasks(&lab).is_err());
        assert_eq!(before, fs::read(&paths[0])?);
        assert!(root.join("daemon-launch").exists());
        assert!(!root.join("unexpected").exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn completed_task_rejects_endpoint_switch_before_native_calls() -> Result<()> {
        let root = state::test_directory("task-endpoint")?;
        let lab = Lab::fixture(root.clone(), "#!/bin/sh\necho called >> calls\nexit 99\n")?;
        let path = root.join("task.json");
        state::write_json_once(
            &path,
            &json!({"state":"complete","checkout_root":root,"docker_endpoint":"unix:///other"}),
        )?;
        assert!(lab.finish(&path, 1).is_err());
        assert!(!root.join("calls").exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}

//! Isolated fake native tools for lifecycle tests. Never invokes Docker or Kubernetes.
use serde_json::{json, Value};
use std::{fs, io::Write, path::PathBuf};
fn main() {
    if std::env::args().nth(1).as_deref() == Some("--hold-lock") {
        let root = PathBuf::from(std::env::args().nth(2).unwrap());
        let _lock = slatedb_kubernetes_controller::evidence::Lock::acquire(&root).unwrap();
        fs::write(root.join("lock-ready"), "ready").unwrap();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1)
    }
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(std::env::var("SLATE_FIXTURE_ROOT")?);
    let mut state: Value = serde_json::from_slice(&fs::read(root.join("native-state.json"))?)?;
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let tool = std::env::args().next().unwrap();
    let tool = std::path::Path::new(&tool)
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    let mut calls = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("native-calls.jsonl"))?;
    writeln!(calls, "{}", json!({"tool":tool,"args":args}))?;
    drop(calls);
    let mut output = String::new();
    let mut failure = None;
    match tool {
        "kind" => match args.first().map(String::as_str) {
            Some("get") => {
                output = state["nodes"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n");
            }
            Some("delete") => {
                let index = args
                    .iter()
                    .position(|v| v == "--kubeconfig")
                    .ok_or("Missing deletion kubeconfig")?;
                fs::write(
                    &args[index + 1],
                    "kind updated only its disposable kubeconfig\n",
                )?;
                let fault = state["kind_fault"].as_str().unwrap_or("").to_owned();
                state["kind_fault"] = Value::Null;
                if fault == "partial" {
                    state["nodes"]
                        .as_object_mut()
                        .unwrap()
                        .remove("slatedb-application-control-plane");
                    failure = Some("Interrupted partial node deletion");
                } else {
                    state["nodes"] = json!({});
                    if fault == "all" {
                        failure = Some("Lost kind deletion response");
                    }
                }
            }
            _ => return Err("Unexpected fake kind command".into()),
        },
        "docker" => match args.first().map(String::as_str) {
            Some("version") => {
                output = state["arch"].as_str().unwrap_or("arm64").into();
            }
            Some("save") => {
                let index = args
                    .iter()
                    .position(|v| v == "--output")
                    .ok_or("Image export needs output")?;
                fs::write(
                    &args[index + 1],
                    b"native image archive fixture; exact transfer required\n",
                )?;
            }
            Some("cp") => {
                let (id, target) = args[2].split_once(':').ok_or("Copy target")?;
                let target = node_file(&root, id, target)?;
                match state["copy_mode"].as_str().unwrap_or("copy") {
                    "missing" => {}
                    "corrupt_same_size" => {
                        let mut bytes = fs::read(&args[1])?;
                        bytes[0] ^= 1;
                        fs::write(&target, bytes)?;
                    }
                    "corrupt" => {
                        fs::write(&target, b"wrong image bytes")?;
                    }
                    "extra" => {
                        fs::copy(&args[1], &target)?;
                        fs::write(target.parent().unwrap().join("foreign"), "preserve")?;
                    }
                    _ => {
                        fs::copy(&args[1], &target)?;
                    }
                }
            }
            Some("exec") => {
                let id = &args[1];
                if args[2] == "ctr" {
                    let native = args.last().ok_or("ctr needs archive")?;
                    let archive = node_file(&root, id, native)?;
                    let bytes = fs::read(&archive)?;
                    if bytes != b"native image archive fixture; exact transfer required\n" {
                        return Err("ctr read wrong or missing image archive".into());
                    }
                    if !state["imports"].is_array() {
                        state["imports"] = json!([]);
                    }
                    let platform = &args[args
                        .iter()
                        .position(|v| v == "--platform")
                        .ok_or("Platform")?
                        + 1];
                    let base = &args[args
                        .iter()
                        .position(|v| v == "--base-name")
                        .ok_or("Repository")?
                        + 1];
                    state["imports"].as_array_mut().unwrap().push(json!({"id":id,"path":native,"bytes":bytes.len(),"platform":platform,"base":base}));
                } else if args[2] == "sh" && args[3] == "-ec" {
                    let script = &args[4];
                    let native = args.last().ok_or("Staging argument")?;
                    let path = node_file(&root, id, native)?;
                    if script.starts_with("test -d /var;") {
                        fs::create_dir_all(path.parent().ok_or("Staging parent")?)?;
                        fs::create_dir(&path)?;
                    } else if script.starts_with("test -f") {
                        use sha2::{Digest, Sha256};
                        let bytes = fs::read(&path)?;
                        output = format!("{}\n{:x}  {native}", bytes.len(), Sha256::digest(&bytes));
                    } else if script.starts_with("test -d ") {
                        let archive = path.join("archive.tar");
                        if archive.exists() {
                            fs::remove_file(archive)?;
                        }
                        fs::remove_dir(path)?;
                    } else {
                        return Err("Unexpected fake import script".into());
                    }
                } else {
                    return Err("Unexpected fake exec command".into());
                }
            }
            Some("inspect") => {
                output = json!([state["nodes"]
                    .get(&args[1])
                    .or_else(|| state["nodes"]
                        .as_object()
                        .unwrap()
                        .values()
                        .find(|v| v["Id"] == args[1]))
                    .ok_or("Missing fake node")?])
                .to_string();
            }
            Some("ps") => {
                let filter = &args[args.iter().position(|a| a == "--filter").unwrap() + 1];
                if filter.starts_with("label=") {
                    output = state["nodes"]
                        .as_object()
                        .unwrap()
                        .keys()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join("\n");
                } else {
                    let name = filter
                        .strip_prefix("name=^/")
                        .unwrap()
                        .strip_suffix('$')
                        .unwrap();
                    if let Some(node) = state["nodes"].get(name) {
                        output = node["Id"].as_str().unwrap().into();
                    }
                }
            }
            Some("volume") => match args[1].as_str() {
                "ls" => {
                    output = state["volumes"]
                        .as_object()
                        .unwrap()
                        .keys()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join("\n")
                }
                "inspect" => {
                    output = json!([state["volumes"]
                        .get(&args[2])
                        .ok_or("Missing fake volume")?])
                    .to_string()
                }
                "rm" => {
                    state["volumes"]
                        .as_object_mut()
                        .unwrap()
                        .remove(&args[2])
                        .ok_or("Unknown volume deletion")?;
                }
                _ => return Err("Unexpected fake volume command".into()),
            },
            Some("unpause") => {
                let node = state["nodes"]
                    .as_object_mut()
                    .unwrap()
                    .values_mut()
                    .find(|v| v["Id"] == args[1])
                    .ok_or("Unknown fault target")?;
                node["State"]["Paused"] = json!(false);
            }
            _ => return Err("Unexpected fake Docker command".into()),
        },
        "kubectl" => {
            let command = &args[6..];
            match command.first().map(String::as_str) {
                Some("create") => {
                    use std::io::Read;
                    let mut input = String::new();
                    std::io::stdin().read_to_string(&mut input)?;
                    let mut pod: Value = serde_json::from_str(&input)?;
                    let name = pod["metadata"]["name"]
                        .as_str()
                        .ok_or("Pod name")?
                        .to_owned();
                    let request: Value = serde_json::from_slice(&fs::read(
                        root.join("results/pod-tasks")
                            .join(&name)
                            .join("request.json"),
                    )?)?;
                    if request["pod"] != pod {
                        return Err("Pod request was not sealed before create".into());
                    }
                    if state["pods"].get(&name).is_some() {
                        failure = Some("Pod AlreadyExists; create refused collision");
                    } else {
                        pod["metadata"]["uid"] = json!(format!("pod-original-{name}"));
                        pod["spec"]["nodeName"] =
                            pod["spec"]["nodeSelector"]["kubernetes.io/hostname"].clone();
                        pod["status"] = json!({"phase":"Pending"});
                        state["pods"][&name] = pod.clone();
                        output = pod.to_string();
                        if state["pod_create_fault"] == "after" {
                            failure = Some("Lost Pod creation response");
                        }
                    }
                }
                Some("get") if command.get(1).is_some_and(|s| s == "pod") => {
                    if let Some(pod) = state["pods"].get(&command[2]) {
                        output = pod.to_string();
                    } else if !command.iter().any(|v| v == "--ignore-not-found") {
                        return Err("Pod absent".into());
                    }
                }
                Some("logs") => {
                    if state["pod_logs_fault"] == "replacement" {
                        state["pods"][&command[1]]["metadata"]["uid"] =
                            json!("foreign-during-logs");
                    }
                    output = state["pod_logs"]
                        .as_str()
                        .unwrap_or("native workload output")
                        .into();
                }
                Some("get") if command.get(1).is_some_and(|s| s == "namespace") => {
                    if let Some(uid) = state["namespace"].as_str() {
                        output = json!({"metadata":{"uid":uid}}).to_string();
                    }
                }
                Some("delete") if command.get(1).is_some_and(|s| s == "--raw") => {
                    let mut input = String::new();
                    use std::io::Read;
                    std::io::stdin().read_to_string(&mut input)?;
                    let request: Value = serde_json::from_str(&input)?;
                    if let Some(name) =
                        command[2].strip_prefix("/api/v1/namespaces/slatedb-lab/pods/")
                    {
                        if state["pod_delete_fault"] == "replacement" {
                            state["pods"][name]["metadata"]["uid"] = json!("foreign-replacement");
                        }
                        state["last_pod_delete"] = request.clone();
                        if request["preconditions"]["uid"] != state["pods"][name]["metadata"]["uid"]
                        {
                            failure = Some("Pod UID precondition failed");
                        } else {
                            state["pods"]
                                .as_object_mut()
                                .ok_or("Pods")?
                                .remove(name)
                                .ok_or("Unknown Pod deletion")?;
                        }
                    } else {
                        if request["preconditions"]["uid"] != state["namespace"] {
                            return Err("Namespace UID precondition failed".into());
                        }
                    }
                    let fault = state["namespace_fault"].as_str().unwrap_or("").to_owned();
                    state["namespace_fault"] = Value::Null;
                    if fault == "before" {
                        failure = Some("Interrupted namespace request");
                    } else {
                        state["namespace"] = Value::Null;
                        if fault == "after" {
                            failure = Some("Lost namespace deletion response");
                        }
                    }
                }
                Some("wait") => {
                    if state["pod_wait_fault"] == "replacement" {
                        if let Some(name) = command.iter().find_map(|v| v.strip_prefix("pod/")) {
                            state["pods"][name] =
                                json!({"metadata":{"uid":"foreign-after-delete"}});
                        }
                    }
                }
                _ => return Err("Unexpected fake Kubernetes command".into()),
            }
        }
        _ => return Err("Fixture invoked with unexpected tool name".into()),
    }
    fs::write(root.join("native-state.json"), serde_json::to_vec(&state)?)?;
    if let Some(error) = failure {
        return Err(error.into());
    }
    print!("{output}");
    Ok(())
}

fn node_file(
    root: &std::path::Path,
    id: &str,
    path: &str,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    if !path.starts_with("/var/lib/slatedb-application-import-")
        || path.contains("..")
        || id.contains('/')
    {
        return Err("Unexpected image staging path".into());
    }
    Ok(root
        .join("node-files")
        .join(id)
        .join(path.strip_prefix('/').unwrap()))
}

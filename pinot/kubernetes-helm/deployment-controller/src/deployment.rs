//! Namespaced Helm resources and exact persistent-claim identities.
use crate::{
    Result,
    cluster::{Lab, NAMESPACE},
    state, tasks, tools,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};
pub fn namespace_uid(lab: &Lab) -> Result<Option<String>> {
    let text = lab.kube(
        &[
            "get",
            "namespace",
            NAMESPACE,
            "--ignore-not-found",
            "-o",
            "json",
        ],
        None,
        30,
    )?;
    if text.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(
            serde_json::from_str::<Value>(&text)?["metadata"]["uid"]
                .as_str()
                .ok_or("Namespace UID")?
                .into(),
        ))
    }
}
fn namespace_owner(lab: &Lab) -> Result<Value> {
    let receipt: Value = state::read_json(&lab.results.join("native-namespace.json"))?;
    lab.bind(&receipt)?;
    if namespace_uid(lab)?.as_deref() != receipt["uid"].as_str() {
        return Err("Namespace identity changed after creation".into());
    }
    Ok(receipt)
}
pub fn inventory(lab: &Lab) -> Result<Value> {
    namespace_owner(lab)?;
    let native:Value=serde_json::from_str(&lab.kube(&["get","statefulsets,deployments,services,configmaps,secrets,persistentvolumeclaims,serviceaccounts,roles,rolebindings,poddisruptionbudgets","-o","json"],None,30)?)?;
    let mut objects = serde_json::Map::new();
    let mut claims = serde_json::Map::new();
    for item in native["items"]
        .as_array()
        .ok_or("Namespace object inventory")?
    {
        let kind = item["kind"].as_str().ok_or("Native object kind")?;
        let name = item["metadata"]["name"].as_str().ok_or("Object name")?;
        let uid = item["metadata"]["uid"].as_str().ok_or("Object UID")?;
        let key = format!("{kind}/{name}");
        if objects.insert(key, uid.into()).is_some() {
            return Err("Duplicate namespace identity".into());
        }
        if kind == "PersistentVolumeClaim" {
            let volume = item["spec"]["volumeName"]
                .as_str()
                .ok_or("Bound PVC volume")?;
            let pv: Value =
                serde_json::from_str(&lab.kube(&["get", "pv", volume, "-o", "json"], None, 30)?)?;
            if pv["spec"]["claimRef"]["uid"] != uid
                || pv["spec"]["claimRef"]["namespace"] != NAMESPACE
            {
                return Err("Persistent volume is not bound to the original claim".into());
            }
            claims.insert(name.into(),json!({"uid":uid,"volume":volume,"pv_uid":pv["metadata"]["uid"],"claim_ref":pv["spec"]["claimRef"],"node_affinity":pv["spec"]["nodeAffinity"],"host_path":pv["spec"]["hostPath"],"local":pv["spec"]["local"]}));
        }
    }
    Ok(json!({"objects":objects,"claims":claims}))
}
pub fn guard(lab: &Lab) -> Result<()> {
    let receipt: Value = state::read_json(&lab.results.join("native-deployment.json"))?;
    lab.bind(&receipt)?;
    namespace_owner(lab)?;
    if inventory(lab)? != receipt["inventory"] {
        return Err("Native chart/dependency resource or PVC identities changed".into());
    }
    Ok(())
}
pub fn rendered_values(lab: &Lab, pins: &BTreeMap<String, String>) -> Result<Value> {
    let mut values: Value = state::read_json(&lab.root.join("deploy/values.json"))?;
    for role in ["controller", "broker", "zookeeper"] {
        values[role]["nodeSelector"]["kubernetes.io/hostname"] = lab.workers[0].clone().into();
    }
    for role in ["controller", "broker", "server"] {
        values[role]["extraEnv"] = json!([{"name":"AWS_EC2_METADATA_DISABLED","value":"true"},{"name":"AWS_CONFIG_FILE","value":"/dev/null"},{"name":"AWS_SHARED_CREDENTIALS_FILE","value":"/dev/null"}]);
    }
    for (name, key) in [("pinot", "image"), ("zookeeper", "zookeeper")] {
        let digest = pins
            .get(name)
            .ok_or("Pinned native image")?
            .split('@')
            .nth(1)
            .ok_or("Pinned digest")?;
        let image = if key == "image" {
            &mut values["image"]
        } else {
            &mut values["zookeeper"]["image"]
        };
        let tag = image["tag"].as_str().ok_or("Pinned chart tag")?;
        image["tag"] = format!("{tag}@{digest}").into();
    }
    Ok(values)
}
fn dependencies(lab: &Lab) -> Result<()> {
    let imports: Value = state::read_json(&lab.results.join("native-imports.json"))?;
    let image = imports["kafka"]["reference"]
        .as_str()
        .ok_or("Imported Kafka")?;
    let mut env = json!({"CLUSTER_ID":"PV6cf7BlQ5y3pIKlNZLbdQ","KAFKA_NODE_ID":"1","KAFKA_PROCESS_ROLES":"broker,controller","KAFKA_CONTROLLER_LISTENER_NAMES":"CONTROLLER","KAFKA_LISTENER_SECURITY_PROTOCOL_MAP":"PLAINTEXT:PLAINTEXT,CONTROLLER:PLAINTEXT","KAFKA_LISTENERS":"PLAINTEXT://:9092,CONTROLLER://:9093","KAFKA_ADVERTISED_LISTENERS":"PLAINTEXT://kafka:9092","KAFKA_INTER_BROKER_LISTENER_NAME":"PLAINTEXT","KAFKA_CONTROLLER_QUORUM_VOTERS":"1@kafka:9093","KAFKA_OFFSETS_TOPIC_REPLICATION_FACTOR":"1","KAFKA_TRANSACTION_STATE_LOG_REPLICATION_FACTOR":"1","KAFKA_TRANSACTION_STATE_LOG_MIN_ISR":"1","KAFKA_LOG_DIRS":"/var/lib/kafka/data","KAFKA_HEAP_OPTS":"-Xms128m -Xmx384m","AWS_EC2_METADATA_DISABLED":"true","AWS_CONFIG_FILE":"/dev/null","AWS_SHARED_CREDENTIALS_FILE":"/dev/null"});
    let environment = env
        .as_object_mut()
        .ok_or("Kafka environment")?
        .iter()
        .map(|(name, value)| json!({"name":name,"value":value}))
        .collect::<Vec<_>>();
    let labels = json!({"app":"kafka"});
    let service = json!({"apiVersion":"v1","kind":"Service","metadata":{"name":"kafka","namespace":NAMESPACE},"spec":{"selector":labels,"publishNotReadyAddresses":true,"ports":[{"name":"broker","port":9092},{"name":"controller","port":9093}]}});
    let stateful = json!({"apiVersion":"apps/v1","kind":"StatefulSet","metadata":{"name":"kafka","namespace":NAMESPACE},"spec":{"serviceName":"kafka","replicas":1,"selector":{"matchLabels":labels},"template":{"metadata":{"labels":labels},"spec":{"nodeSelector":{"kubernetes.io/hostname":lab.workers[0]},"securityContext":{"fsGroup":1000},"containers":[{"name":"kafka","image":image,"imagePullPolicy":"Never","env":environment,"resources":{"requests":{"cpu":"100m","memory":"256Mi"},"limits":{"cpu":"1","memory":"1Gi"}},"ports":[{"containerPort":9092},{"containerPort":9093}],"volumeMounts":[{"name":"data","mountPath":"/var/lib/kafka/data"}],"readinessProbe":{"tcpSocket":{"port":9092},"periodSeconds":2,"failureThreshold":60},"startupProbe":{"tcpSocket":{"port":9092},"periodSeconds":2,"failureThreshold":120}}]}},"volumeClaimTemplates":[{"metadata":{"name":"data"},"spec":{"accessModes":["ReadWriteOnce"],"resources":{"requests":{"storage":"2Gi"}}}}]}});
    lab.apply(&json!({"apiVersion":"v1","kind":"List","items":[service,stateful]}))?;
    lab.kube(
        &["rollout", "status", "statefulset/kafka", "--timeout=240s"],
        None,
        250,
    )?;
    Ok(())
}
pub fn up(lab: &Lab) -> Result<()> {
    lab.owner(false)?;
    tasks::no_pending(lab)?;
    for name in [
        "native-bootstrap-intent.json",
        "native-teardown-intent.json",
        "native-destroy-intent.json",
        "native-verified-down",
    ] {
        if fs::symlink_metadata(lab.results.join(name)).is_ok() {
            return Err("Pending lifecycle prevents setup".into());
        }
    }
    if lab.results.join("native-deployment.json").exists() {
        lab.ready()?;
        verify_workload_source(lab)?;
        crate::history::verify_all(lab)?;
        return Ok(());
    }
    let ns = lab.results.join("native-namespace.json");
    if !ns.exists() {
        if namespace_uid(lab)?.is_some() {
            return Err("Unreceipted namespace will not be adopted".into());
        }
        let intent = lab.results.join("native-namespace-intent.json");
        if intent.exists() {
            return Err(
                "Ambiguous namespace creation; inspect original token/UID before retrying".into(),
            );
        }
        let owner = lab.owner(false)?;
        let token = state::unique_name()?;
        let request = json!({"apiVersion":"v1","kind":"Namespace","metadata":{"name":NAMESPACE,"annotations":{"examples.owner-token":token}}});
        state::write_json_once(
            &intent,
            &json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"generation":owner["generation"],"token":token,"request":request}),
        )?;
        let file = lab.document("namespace-create", &request)?;
        let response: Value = serde_json::from_str(&lab.kube(
            &["create", "-f", "-", "-o", "json"],
            Some(&file),
            30,
        )?)?;
        if response["metadata"]["annotations"]["examples.owner-token"] != token {
            return Err("Namespace create token mismatch".into());
        }
        state::write_json_once(
            &ns,
            &json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"uid":response["metadata"]["uid"],"token":token}),
        )?;
        state::remove(&intent)?;
    }
    namespace_owner(lab)?;
    let config = json!({"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"delivery-config","namespace":NAMESPACE},"data":{"schema.json":fs::read_to_string(lab.root.join("deploy/schema.json"))?,"table.json":fs::read_to_string(lab.root.join("deploy/table.json"))?}});
    lab.apply(&config)?;
    dependencies(lab)?;
    let chart = tools::chart(lab)?;
    let values = rendered_values(lab, &tools::images(lab)?)?;
    let path = lab.document("helm-values", &values)?;
    let cfg = lab.kubeconfig();
    let common = [
        "--kubeconfig",
        cfg.to_str().ok_or("kubeconfig")?,
        "--kube-context",
        &lab.context,
        "--namespace",
        NAMESPACE,
    ];
    let mut render = common.to_vec();
    render.extend([
        "template",
        "pinot",
        chart.to_str().ok_or("chart")?,
        "--values",
        path.to_str().ok_or("values")?,
    ]);
    let rendered = lab.run("helm", &render, None, 60)?;
    let rendered_path = lab
        .results
        .join(format!("native-rendered-chart-{}.yaml", state::now()?));
    state::write_once(&rendered_path, rendered.as_bytes())?;
    let dry_run = lab.kube(
        &["create", "--dry-run=client", "-f", "-", "-o", "json"],
        Some(&rendered_path),
        60,
    )?;
    chart_objects(&dry_run)?;
    let mut install = common.to_vec();
    install.extend([
        "upgrade",
        "--install",
        "pinot",
        chart.to_str().ok_or("chart")?,
        "--values",
        path.to_str().ok_or("values")?,
        "--wait",
        "--timeout",
        "10m",
    ]);
    lab.run("helm", &install, None, 620)?;
    for name in ["controller", "broker"] {
        lab.apply(&json!({"apiVersion":"v1","kind":"Service","metadata":{"name":name,"namespace":NAMESPACE},"spec":{"type":"ExternalName","externalName":format!("pinot-{name}.{NAMESPACE}.svc.cluster.local")}}))?;
    }
    let pods: Value = serde_json::from_str(&lab.kube(
        &["get", "pods", "-l", "component=server", "-o", "json"],
        None,
        30,
    )?)?;
    let nodes = pods["items"]
        .as_array()
        .ok_or("Server pods")?
        .iter()
        .map(|p| p["spec"]["nodeName"].as_str().ok_or("Server worker"))
        .collect::<std::result::Result<BTreeSet<_>, _>>()?;
    if nodes != lab.workers.iter().map(String::as_str).collect() {
        return Err("Expected three servers on distinct owned workers".into());
    }
    let receipt = json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"chart_sha256":tools::CHART_SHA,"inventory":inventory(lab)?});
    verify_workload_source(lab)?;
    state::write_json_once(&lab.results.join("native-deployment.json"), &receipt)?;
    tasks::workload(lab, &["health"])?;
    if lab.results.join("native-control-case").exists() {
        crate::history::verify_all(lab)?;
    } else {
        if lab.results.join("native-state/cases").exists() {
            return Err("Existing unreceipted control corpus; inspect before retry".into());
        }
        let run = crate::scenarios::trial(lab, "healthy", 10000, 128)?;
        state::write_once(&lab.results.join("native-control-case"), run.as_bytes())?;
    }
    Ok(())
}

/// Exercise the same Pod identity path before any init/seed command, and again
/// on retained setup. Source mode only reads the built image's source manifest.
fn verify_workload_source(lab: &Lab) -> Result<()> {
    let owner = lab.owner(false)?;
    let expected = owner["image"]["embedded_source"]
        .as_str()
        .ok_or("Built workload source manifest")?;
    let task = tasks::launch(
        lab,
        &format!("source-{}", state::now()?),
        &["source"],
        &[],
        None,
    )?;
    let observed = tasks::finish(lab, &task, 120)?;
    let passed = observed == expected;
    use sha2::{Digest, Sha256};
    state::write_json_once(
        &lab.results
            .join(format!("native-source-check-{}.json", state::now()?)),
        &json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"generation":owner["generation"],"passed":passed,"workload_docker_id":owner["image"]["docker_image_id"],"expected_sha256":format!("{:x}",Sha256::digest(expected.as_bytes())),"observed_sha256":format!("{:x}",Sha256::digest(observed.as_bytes())),"task_receipt":task.file_name().and_then(|name|name.to_str()).ok_or("Task receipt name")?,"task_receipt_sha256":state::hash_file(&task)?,"scope":"Read-only native source-manifest execution before data initialization; no seeding or benchmark"}),
    )?;
    if !passed {
        return Err("Kubernetes workload embedded source differs from sealed built image".into());
    }
    Ok(())
}

/// kubectl emits a JSON stream for multi-document YAML, rather than necessarily
/// wrapping resources in one List. Decode every document before allowing Helm.
fn chart_objects(text: &str) -> Result<Vec<Value>> {
    let mut objects = Vec::new();
    for document in serde_json::Deserializer::from_str(text).into_iter::<Value>() {
        let document = document?;
        if !document.is_object() {
            return Err("Chart dry-run document must be a JSON object".into());
        }
        if document["kind"] == "List" {
            chart_namespace(&document)?;
            if document["apiVersion"] != "v1" {
                return Err("Unsupported chart List wrapper version".into());
            }
            let items = document["items"]
                .as_array()
                .filter(|items| !items.is_empty())
                .ok_or("Chart List requires nonempty object items")?;
            for item in items {
                validate_chart_object(item)?;
                objects.push(item.clone());
            }
        } else {
            validate_chart_object(&document)?;
            objects.push(document);
        }
    }
    if objects.is_empty() {
        return Err("Chart dry-run did not contain any resources".into());
    }
    Ok(objects)
}
fn validate_chart_object(object: &Value) -> Result<()> {
    let allowed = BTreeSet::from([
        "ConfigMap",
        "Secret",
        "StatefulSet",
        "Deployment",
        "Service",
        "PodDisruptionBudget",
        "ServiceAccount",
        "Role",
        "RoleBinding",
        "Job",
    ]);
    if !object.is_object()
        || object["kind"]
            .as_str()
            .is_none_or(|kind| !allowed.contains(kind))
        || object["apiVersion"].as_str().is_none_or(str::is_empty)
        || !object["metadata"].is_object()
        || object["metadata"]["name"]
            .as_str()
            .is_none_or(str::is_empty)
    {
        return Err("Pinned chart rendered an invalid/unexpected/cluster-scoped resource".into());
    }
    chart_namespace(object)
}
fn chart_namespace(object: &Value) -> Result<()> {
    if let Some(metadata) = object.get("metadata") {
        if !metadata.is_object() {
            return Err("Invalid chart metadata object".into());
        }
        if let Some(namespace) = metadata.get("namespace")
            && namespace.as_str() != Some(NAMESPACE)
        {
            return Err("Pinned chart rendered an unexpected namespace".into());
        }
    }
    Ok(())
}
#[cfg(test)]
mod chart_stream_tests {
    use super::*;
    fn resource(kind: &str, name: &str) -> Value {
        json!({"apiVersion":"v1","kind":kind,"metadata":{"name":name,"namespace":NAMESPACE}})
    }
    #[test]
    fn standalone_list_and_pretty_json_stream_are_all_normalized() -> Result<()> {
        let first = resource("ServiceAccount", "pinot");
        let second = resource("ConfigMap", "pinot-config");
        let third = resource("Service", "pinot-controller");
        assert_eq!(
            chart_objects(&serde_json::to_string(&first)?)?,
            vec![first.clone()]
        );
        let list = json!({"apiVersion":"v1","kind":"List","items":[second,third]});
        let stream = format!(
            "{}\n{}\n",
            serde_json::to_string_pretty(&first)?,
            serde_json::to_string_pretty(&list)?
        );
        let objects = chart_objects(&stream)?;
        assert_eq!(objects.len(), 3);
        assert_eq!(objects[0], first);
        assert_eq!(objects[1], second);
        assert_eq!(objects[2], third);
        Ok(())
    }
    #[test]
    fn every_stream_document_and_list_item_is_checked() -> Result<()> {
        let good = resource("Service", "safe");
        for bad in [
            resource("Namespace", "foreign-cluster-scope"),
            json!({"apiVersion":"v1","kind":"Service","metadata":{"name":"foreign","namespace":"other"}}),
            json!({"apiVersion":"v1","kind":"Service","metadata":{"name":"bad","namespace":7}}),
            Value::Null,
            json!([]),
        ] {
            let stream = format!("{}\n{}", good, bad);
            assert!(chart_objects(&stream).is_err());
            assert!(
                chart_objects(
                    &json!({"apiVersion":"v1","kind":"List","items":[good,bad]}).to_string()
                )
                .is_err()
            );
        }
        Ok(())
    }
    #[test]
    fn malformed_trailing_empty_and_invalid_lists_never_drop_failures() -> Result<()> {
        let good = resource("Service", "safe");
        let cases = [
            String::new(),
            " \n\t".into(),
            format!("{good}\nnot-json"),
            format!("{good}\n{{"),
            json!({"apiVersion":"v1","kind":"List"}).to_string(),
            json!({"apiVersion":"v1","kind":"List","items":[]}).to_string(),
            json!({"apiVersion":"v1","kind":"List","items":{}}).to_string(),
            json!({"apiVersion":"v1","kind":"List","metadata":7,"items":[good]}).to_string(),
            json!({"apiVersion":"v1","kind":"List","metadata":{"namespace":"other"},"items":[good]}).to_string(),
            json!({"apiVersion":"v1","kind":"List","items":[{"apiVersion":"v1","kind":"List","items":[good]}]}).to_string(),
        ];
        for text in cases {
            assert!(chart_objects(&text).is_err(), "accepted {text}");
        }
        Ok(())
    }
}

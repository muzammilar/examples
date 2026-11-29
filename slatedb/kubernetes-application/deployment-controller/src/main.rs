use anyhow::{ensure, Context, Result};
use slatedb_kubernetes_controller::{evidence::*, lifecycle, pods::Lab, report, scenarios};
fn main() -> Result<()> {
    let action = std::env::args()
        .nth(1)
        .context("Use Make lifecycle targets")?;
    let root = std::env::current_dir()?.canonicalize()?;
    if action == "replay" {
        println!("{}", serde_json::to_string_pretty(&report::curate(&root)?)?);
        return Ok(());
    }
    source_manifest(&root)?;
    let _lock = Lock::acquire(&root.join("results"))?;
    lifecycle::require_active(&root.join("results"), &action)?;
    if action == "report" {
        let value = report::curate(&root)?;
        publish(&root.join("results/native-report.json"), &value)?;
        println!("{}", serde_json::to_string_pretty(&value["matrix"])?);
        ensure!(
            value["qualification_complete"] == true,
            "Failed/incomplete evidence remains; report preserved"
        );
        return Ok(());
    }
    let mut lab = Lab::new(root)?;
    lab.native.observe_signals()?;
    lab.connect()?;
    match action.as_str() {
        "kind-up" => lifecycle::kind_up(&lab)?,
        "up" => lifecycle::up(&lab)?,
        "test" => {
            lab.owner()?;
            lab.verify_all()?
        }
        "down" => lifecycle::down(&lab)?,
        "kind-down" => lifecycle::destroy(&lab)?,
        "status" => {
            if lab.results.join("bootstrap-intent.json").exists() {
                println!("{}", load(&lab.results.join("bootstrap-intent.json"))?);
                println!("{}", lab.nodes()?);
            } else {
                lab.owner()?;
                println!("{}", lab.kube(&["get", "pods,pvc", "-o", "wide"], "")?);
            }
        }
        "benchmark" | "failover" | "backend-restart" | "smoke" => {
            scenarios::execute(&lab, &action)?
        }
        "reconcile-pre-input" => {
            scenarios::reconcile_pre_input(&lab, &std::env::var("RUN").context("RUN is required")?)?
        }
        _ => anyhow::bail!("Unknown lifecycle action {action}"),
    };
    Ok(())
}

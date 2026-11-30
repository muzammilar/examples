mod cluster;
mod deployment;
mod history;
mod image_alias;
mod native_report;
mod oci_image;
mod process;
mod report;
mod resources;
mod scenarios;
mod source;
mod state;
mod tasks;
mod teardown;
mod tools;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
fn run() -> Result<()> {
    let action = std::env::args()
        .nth(1)
        .ok_or("Use Make lifecycle targets")?;
    if std::env::args().count() != 2
        || ![
            "build",
            "kind-up",
            "up",
            "test",
            "benchmark",
            "failover",
            "down",
            "kind-down",
            "status",
            "report",
            "historical-replay",
            "finish-tasks",
            "finish-bootstrap",
        ]
        .contains(&action.as_str())
    {
        return Err("Unknown action or unexpected arguments".into());
    }
    let root = std::env::current_dir()?.canonicalize()?;
    if !root.join("deploy/values.json").is_file() {
        return Err("Run through this example's Makefile".into());
    }
    state::real_tree(&root.join("results"), true)?;
    let _lock = state::ControllerLock::acquire(&root.join("results"))?;
    if action == "historical-replay" {
        return report::replay(&root);
    }
    source::controller_source(&root)?;
    if action == "report" {
        return report::publish(&root);
    }
    let lab = cluster::Lab::new(root)?;
    match action.as_str() {
        "build" => {
            cluster::build_preflight(&lab)?;
            tools::build(&lab).map(|_| ())
        }
        "kind-up" => cluster::bootstrap(&lab),
        "finish-bootstrap" => cluster::finish_bootstrap(&lab),
        "up" => deployment::up(&lab),
        "test" => {
            lab.ready()?;
            history::verify_all(&lab).map(|_| ())
        }
        "benchmark" => scenarios::benchmark(&lab),
        "failover" => scenarios::trial(
            &lab,
            "worker-loss",
            scenarios::setting("ROWS", 100000, 129, 1000000)?,
            128,
        )
        .map(|_| ()),
        "down" => teardown::down(&lab),
        "kind-down" => teardown::destroy(&lab),
        "status" => {
            lab.owner(false)?;
            println!(
                "{}",
                lab.kube(&["get", "pods,pvc", "-o", "wide"], None, 30)?
            );
            Ok(())
        }
        "finish-tasks" => tasks::finish_tasks(&lab),
        _ => unreachable!(),
    }
}

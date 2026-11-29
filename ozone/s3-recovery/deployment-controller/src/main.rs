mod deployment;
mod diagnostics;
mod history;
mod lifecycle;
mod native_report;
mod ownership;
mod process;
mod report;
mod resources;
mod scenarios;
mod source;
mod state;
mod tasks;
mod teardown;
mod topology;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
fn run() -> Result<()> {
    let action = std::env::args()
        .nth(1)
        .ok_or("Use Make lifecycle targets")?;
    if action != "cli" && std::env::args().count() != 2 {
        return Err("Exactly one action is required".into());
    }
    if ![
        "docker-up",
        "up",
        "test",
        "down",
        "docker-down",
        "status",
        "check",
        "preserve-stop",
        "om-failover",
        "datanode-loss",
        "replica-check",
        "rolling-restart",
        "report",
        "historical-replay",
        "cli",
        "finish-tasks",
        "recover-direct-memory",
        "reconfigure-before-input",
    ]
    .contains(&action.as_str())
    {
        return Err(format!("Unknown controller action {action:?}").into());
    }
    let root = std::env::current_dir()?.canonicalize()?;
    if !root.join("compose.yaml").is_file() {
        return Err("Run through this example's Makefile".into());
    }
    state::real_tree(&root.join("results"), true)?;
    let _lock = state::ControllerLock::acquire(&root.join("results"))?;
    if action == "report" {
        return report::publish(&root);
    }
    if action == "historical-replay" {
        return report::replay(&root);
    }
    source::controller_source(&root)?;
    let lab = deployment::Lab::new(root)?;
    if action == "cli" {
        lab.ready()?;
        let mut args = std::env::args().skip(2).collect::<Vec<_>>();
        if args.first().is_some_and(|s| s == "--") {
            args.remove(0);
        }
        if args.is_empty() {
            args = [
                "admin",
                "om",
                "roles",
                "--service-id",
                "omservice",
                "--json",
            ]
            .map(str::to_owned)
            .to_vec();
        }
        println!(
            "{}",
            lab.admin(&args.iter().map(String::as_str).collect::<Vec<_>>())?
        );
        return Ok(());
    }
    lab.run(&action)
}

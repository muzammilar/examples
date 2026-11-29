mod checks;
mod command;
mod lab;
mod ownership;
mod source;
mod state;
mod teardown;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    command::observe_termination()?;
    let mut args = std::env::args().skip(1);
    let action = args
        .next()
        .ok_or("Use the example's Make lifecycle targets")?;
    if args.next().is_some()
        || !matches!(
            action.as_str(),
            "docker-up" | "up" | "test" | "down" | "docker-down" | "status"
        )
    {
        return Err(format!("Unknown lifecycle action {action:?}").into());
    }
    let root = std::env::current_dir()?.canonicalize()?;
    if !root.join("compose.yaml").is_file() {
        return Err("Run from this example through Make".into());
    }
    let _lock = state::ControllerLock::acquire(&root.join("results"))?;
    let engine = command::Engine::local(root).await?;
    lab::Lab::new(engine).run(&action).await
}

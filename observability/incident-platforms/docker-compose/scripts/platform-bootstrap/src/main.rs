mod clickstack;
mod docker;
mod signoz;
mod tempo;
mod workflow;
use serde_json::{Value, json};
use std::{
    env,
    io::{self, Read, Write},
};
fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    if args.as_slice() == ["--source-sha256"] {
        println!("{}", env!("BOOTSTRAP_SOURCE_SHA256"));
        return io::stdout().flush();
    }
    let [mode] = args.as_slice() else {
        return Err(invalid(
            "Expected bootstrap, clickstack-bootstrap, signoz-bootstrap, active, replay or tempo-routing",
        ));
    };
    if ![
        "bootstrap",
        "clickstack-bootstrap",
        "signoz-bootstrap",
        "active",
        "replay",
        "tempo-routing",
    ]
    .contains(&mode.as_str())
    {
        return Err(invalid("Unknown native platform operation"));
    }
    let mut body = Vec::new();
    io::stdin()
        .take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut body)?;
    if body.len() > 4 * 1024 * 1024 {
        return Err(invalid("Oversized native platform request"));
    }
    let request: Value = serde_json::from_slice(&body).map_err(io::Error::other)?;
    let value = if mode == "tempo-routing" {
        tempo::compare(&request)?
    } else if mode == "replay" {
        workflow::replay(&request)?
    } else {
        let mut driver = docker::Docker::open(&env::current_dir()?, &request, mode)?;
        let result = if mode == "clickstack-bootstrap" {
            clickstack::run(&mut driver)
        } else if mode == "signoz-bootstrap" {
            signoz::run(&mut driver, request["attempt"].as_str().unwrap())
        } else if mode == "bootstrap" {
            workflow::bootstrap(&mut driver)
        } else {
            workflow::active(&mut driver)
        };
        if let Err(error) = result {
            if let Err(saved) = driver.failure(&error) {
                return Err(invalid(format!("{error}; failure receipt: {saved}")));
            }
            return Err(error);
        }
        json!({"native_roles_ready":true,"source_qualified":false,"evidence":driver.destination})
    };
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, &value).map_err(io::Error::other)?;
    writeln!(out)?;
    out.flush()
}

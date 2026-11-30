//! ClickStack metadata-first bootstrap on the shared bounded command transport.
use crate::{
    bootstrap_command::{Platform, Session, Transport},
    invalid,
};
use serde_json::{Value, json};
use std::{io, path::Path, time::Duration};

const SCRIPT: &str = r#"
const [url,method,body,cookie,token]=process.argv.slice(1);
const headers={'Content-Type':'application/json'};
if(cookie)headers.Cookie=cookie;
if(token)headers.Authorization=token;
const response=await fetch(url,{method,headers,body:body==='null'?undefined:body,redirect:'manual',signal:AbortSignal.timeout(5000)});
const decoder=new TextDecoder();
let text='',bytes=0;
const reader=response.body?.getReader();
if(reader){
  try{
    while(true){
      const {done,value}=await reader.read();
      if(done)break;
      bytes+=value.byteLength;
      if(bytes>1048576){await reader.cancel();throw Error('Oversized native API response');}
      text+=decoder.decode(value,{stream:true});
    }
    text+=decoder.decode();
  }finally{reader.releaseLock();}
}
console.log(JSON.stringify({status:response.status,body:text,cookies:response.headers.getSetCookie()}));
"#;
const SCOPE: &str =
    "App/Mongo/source defaults and empty ingress probes; workload correctness is separate";
fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|s| (*s).to_owned()).collect()
}
fn request(
    t: &mut impl Transport,
    pod: &str,
    endpoint: &str,
    body: Value,
    cookie: &str,
    token: &str,
) -> io::Result<Value> {
    let url = match endpoint {
        "/ready" | "/installation" | "/login/password" | "/register/password" | "/team"
        | "/connections" | "/sources" => format!("http://127.0.0.1:8000{endpoint}"),
        "/collector-health" => "http://clickstack-collector:13133/".into(),
        "/collector-logs" => "http://clickstack-collector:4318/v1/logs".into(),
        _ => return Err(invalid("Unexpected ClickStack endpoint")),
    };
    let mut command = args(&[
        "exec",
        pod,
        "--container",
        "app",
        "--",
        "node",
        "--input-type=module",
        "-e",
        SCRIPT,
    ]);
    command.extend([
        url,
        if body.is_null() { "GET" } else { "POST" }.into(),
        body.to_string(),
        cookie.into(),
        token.into(),
    ]);
    let value = t.kube(&command, Duration::from_secs(20))?;
    if !value["status"]
        .as_u64()
        .is_some_and(|s| (100..=599).contains(&s))
        || !value["body"].is_string()
        || !value["cookies"]
            .as_array()
            .is_some_and(|cookies| cookies.iter().all(Value::is_string))
    {
        return Err(invalid("Malformed native API response"));
    }
    Ok(value)
}
fn bootstrap(t: &mut impl Transport) -> io::Result<()> {
    t.kube(
        &args(&[
            "rollout",
            "status",
            "deployment/clickstack-app",
            "--timeout=180s",
        ]),
        Duration::from_secs(190),
    )?;
    let pods = t.kube(
        &args(&[
            "get",
            "pods",
            "--selector",
            "app.kubernetes.io/instance=clickstack,app=clickstack",
            "-o",
            "json",
        ]),
        Duration::from_secs(20),
    )?;
    let pods: Vec<_> = pods["items"]
        .as_array()
        .ok_or_else(|| invalid("Expected Kubernetes Pod list"))?
        .iter()
        .filter(|p| p["metadata"]["deletionTimestamp"].is_null())
        .collect();
    if pods.len() != 1 {
        return Err(invalid("Expected exactly one owned native application Pod"));
    }
    let pod = pods[0]["metadata"]["name"]
        .as_str()
        .filter(|s| !s.is_empty() && !s.starts_with('-'))
        .ok_or_else(|| invalid("Invalid application Pod name"))?;
    let ready = request(t, pod, "/ready", Value::Null, "", "")?;
    t.save("ready.json", &ready)?;
    if ready["status"] != 200 {
        return Err(invalid("Native application is not ready"));
    }
    let installation = request(t, pod, "/installation", Value::Null, "", "")?;
    t.save("installation-before.json", &installation)?;
    let body: Value =
        serde_json::from_str(installation["body"].as_str().unwrap()).map_err(io::Error::other)?;
    let exists = body["isTeamExisting"]
        .as_bool()
        .ok_or_else(|| invalid("Invalid native installation state"))?;
    let mut credentials =
        json!({"email":"incident@example.test","password":"Local-Incident-P4ssword!"});
    if !exists {
        credentials["confirmPassword"] = credentials["password"].clone();
    }
    let auth = request(
        t,
        pod,
        if exists {
            "/login/password"
        } else {
            "/register/password"
        },
        credentials,
        "",
        "",
    )?;
    t.save("native-auth.json", &auth)?;
    let cookies = auth["cookies"].as_array().unwrap();
    if !matches!(auth["status"].as_u64(), Some(200 | 302 | 303)) || cookies.is_empty() {
        return Err(invalid("Native metadata login/registration failed"));
    }
    let cookie = cookies
        .iter()
        .map(|c| c.as_str().unwrap().split(';').next().unwrap())
        .collect::<Vec<_>>()
        .join("; ");
    for endpoint in ["/team", "/connections", "/sources"] {
        let value = request(t, pod, endpoint, Value::Null, &cookie, "")?;
        t.save(&format!("{}.json", &endpoint[1..]), &value)?;
        if value["status"] != 200 {
            return Err(invalid(format!("Native metadata API failed: {endpoint}")));
        }
    }
    let started = t.elapsed();
    loop {
        if crate::bootstrap_command::interrupted() {
            return Err(invalid("Bootstrap interrupted"));
        }
        if t.elapsed().saturating_sub(started) >= Duration::from_secs(90) {
            return Err(invalid("Native collector did not become ready"));
        }
        match request(t, pod, "/collector-health", Value::Null, "", "") {
            Ok(value) => {
                t.save("collector-health.json", &value)?;
                if value["status"] == 200 {
                    break;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(error) => return Err(error),
        }
        t.pause();
    }
    let unauthorized = request(t, pod, "/collector-logs", json!({}), "", "")?;
    let authorized = request(
        t,
        pod,
        "/collector-logs",
        json!({}),
        "",
        "local-incident-ingestion-token-only",
    )?;
    t.save(
        "ingress-auth.json",
        &json!({"unauthorized":unauthorized,"authorized":authorized}),
    )?;
    if !matches!(unauthorized["status"].as_u64(), Some(401 | 403)) || authorized["status"] != 200 {
        return Err(invalid("Native ingress authentication contract failed"));
    }
    Ok(())
}

pub fn run(root: &Path, request: &Value) -> io::Result<Value> {
    let mut session = Session::open(root, request, Platform::ClickStack)?;
    let outcome = bootstrap(&mut session);
    session.finish(outcome, SCOPE)
}

/// Offline replay of retained HTTP envelopes; Pod discovery and time are projections.
pub fn replay(request: &Value) -> io::Result<Value> {
    struct Saved {
        responses: Value,
        published: serde_json::Map<String, Value>,
        tick: std::cell::Cell<u64>,
    }
    impl Transport for Saved {
        fn kube(&mut self, argv: &[String], _: Duration) -> io::Result<Value> {
            match argv[0].as_str() {
                "rollout" => Ok(Value::Null),
                "get" => Ok(json!({"items":[{"metadata":{"name":"clickstack-app-fixture"}}]})),
                "exec" => {
                    let url = argv[9].as_str();
                    let key = match url {
                        "http://127.0.0.1:8000/installation" => "installation-before",
                        "http://127.0.0.1:8000/login/password"
                        | "http://127.0.0.1:8000/register/password" => "native-auth",
                        "http://clickstack-collector:13133/" => "collector-health",
                        "http://clickstack-collector:4318/v1/logs" => {
                            let auth = if argv[13].is_empty() {
                                "unauthorized"
                            } else {
                                "authorized"
                            };
                            return self
                                .responses
                                .get("ingress-auth")
                                .and_then(|v| v.get(auth))
                                .cloned()
                                .ok_or_else(|| invalid("Unavailable archived ingress response"));
                        }
                        _ => url
                            .strip_prefix("http://127.0.0.1:8000/")
                            .ok_or_else(|| invalid("Invalid replay endpoint"))?,
                    };
                    self.responses.get(key).cloned().ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::WouldBlock,
                            "Unavailable archived collector response",
                        )
                    })
                }
                _ => Err(invalid("Unexpected replay command")),
            }
        }
        fn save(&mut self, name: &str, value: &Value) -> io::Result<()> {
            self.published.insert(name.into(), value.clone());
            Ok(())
        }
        fn elapsed(&self) -> Duration {
            let now = self.tick.get();
            self.tick.set(now + 45);
            Duration::from_secs(now)
        }
        fn pause(&mut self) {}
    }
    let mut saved = Saved {
        responses: request["responses"].clone(),
        published: Default::default(),
        tick: Default::default(),
    };
    let outcome = match bootstrap(&mut saved) {
        Ok(()) => {
            saved.save(
                "status.json",
                &json!({"native_bootstrap_passed":true,"scope":SCOPE}),
            )?;
            json!({"passed":true})
        }
        Err(error) => {
            json!({"passed":false,"error":error.to_string(),"type":if error.to_string()=="Native collector did not become ready" {"TimeoutError"} else {"RuntimeError"}})
        }
    };
    Ok(json!({"published":saved.published,"outcome":outcome}))
}

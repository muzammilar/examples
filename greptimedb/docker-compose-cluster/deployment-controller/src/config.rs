use serde_json::{Map, Value};
pub fn files() -> Value {
    let mut files = Map::new();
    for index in 0..9 {
        let body = r###"metadata_dir = "/meta"
data_dir = "/data"
metadata_snapshots_dir = "/meta/snapshots"
db_engine = "sqlite"
replication_factor = 3
consistency_mode = "consistent"
metadata_fsync = true
data_fsync = true
metadata_auto_snapshot_interval = "1h"
compression_level = "none"
block_size = "1M"
block_ram_buffer_max = "64MiB"
rpc_secret = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1"
rpc_timeout_msec = 5000
rpc_bind_addr = "0.0.0.0:3901"
rpc_public_addr = "garage{index}:3901"
[s3_api]
api_bind_addr = "0.0.0.0:3900"
s3_region = "us-east-1"
[admin]
api_bind_addr = "0.0.0.0:3903"
admin_token = "local-only-garage-admin-token"
"###
        .replace("{index}", &index.to_string());
        files.insert(format!("garage{index}.toml"), Value::String(body));
    }
    let mut proxy = r###"global
  maxconn 256
resolvers docker
  nameserver dns 127.0.0.11:53
  resolve_retries 3
  timeout resolve 1s
  timeout retry 1s
  hold valid 2s
  hold nx 2s
  hold timeout 2s
  hold refused 2s
  hold other 2s
defaults
  mode http
  timeout connect 3s
  timeout client 60s
  timeout server 60s
frontend s3
  bind :9000
  default_backend garage
frontend health
  bind :8404
  http-request return status 200 content-type text/plain string ready
backend garage
  balance roundrobin
"###
    .to_owned();
    for index in 0..9 {
        proxy.push_str(&format!("  server garage{index} garage{index}:3900 check resolvers docker resolve-prefer ipv4 init-addr libc,none inter 1s fall 2 rise 2\n"));
    }
    files.insert("haproxy.cfg".into(), Value::String(proxy));
    Value::Object(files)
}

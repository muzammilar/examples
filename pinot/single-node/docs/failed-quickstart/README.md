# QuickStart route discovery on an internal network

Pinot **1.6.0**, native `QuickStart -type EMPTY`, one all-in-one container.
It exited **255** before the controller started, with **zero ingested input rows**:

```text
java.io.UncheckedIOException: java.net.SocketException: Network is unreachable
NetUtils.getHostAddress → StartControllerCommand.getControllerConf
```

Tagged [`NetUtils`](https://github.com/apache/pinot/blob/release-1.6.0/pinot-spi/src/main/java/org/apache/pinot/spi/utils/NetUtils.java)
discovers an address by connecting a UDP socket to a public dummy address.
That requires a route, not necessarily successful Internet communication. Docker's
internal network has no default outbound route. The QuickStart runner leaves
`controllerHost` unset, so that path runs before generic config overrides apply.

`compose.yaml` retains the minimal negative reproducer, with a distinct project
name to protect the working example:

```sh
docker compose -f docs/failed-quickstart/compose.yaml up
docker compose -f docs/failed-quickstart/compose.yaml down --volumes
```

The working parent uses standard native startup commands with explicit private
hosts. No external route, custom Java patch, schema reset or source replay is
needed. Original logs and exit state remain ignored under the parent's `results/`.
The original empty unused volume was verified empty and removed after preserving
the finding; no acknowledged application data existed in that failed attempt.

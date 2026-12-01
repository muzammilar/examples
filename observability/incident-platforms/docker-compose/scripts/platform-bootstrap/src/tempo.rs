use crate::invalid;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io;

#[derive(PartialEq, Eq)]
struct Span {
    trace: String,
    id: String,
    parent: String,
    name: String,
    start: u64,
    end: u64,
}

fn text<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    value[key]
        .as_str()
        .ok_or_else(|| invalid(format!("Missing or invalid Tempo {key}")))
}

fn nanos(value: &Value) -> io::Result<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        .ok_or_else(|| invalid("Invalid Tempo span timestamp"))
}

fn list(value: Option<&Value>) -> io::Result<&[Value]> {
    value.map_or(Ok(&[]), |value| {
        value
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| invalid("Invalid Tempo span envelope"))
    })
}

fn project(body: &str) -> io::Result<Vec<Span>> {
    let value: Value = serde_json::from_str(body).map_err(io::Error::other)?;
    let trace = value.get("trace").unwrap_or(&value);
    if !trace.is_object() {
        return Err(invalid("Invalid Tempo trace envelope"));
    }
    let batches = list(trace.get("batches").or_else(|| trace.get("resourceSpans")))?;
    let mut spans = Vec::new();
    for batch in batches {
        if !batch.is_object() {
            return Err(invalid("Invalid Tempo resource span envelope"));
        }
        for scope in list(batch.get("scopeSpans"))? {
            if !scope.is_object() {
                return Err(invalid("Invalid Tempo scope span envelope"));
            }
            for span in list(scope.get("spans"))? {
                spans.push(Span {
                    trace: text(span, "traceId")?.into(),
                    id: text(span, "spanId")?.into(),
                    parent: if span.get("parentSpanId").is_some() {
                        text(span, "parentSpanId")?.into()
                    } else {
                        String::new()
                    },
                    name: text(span, "name")?.into(),
                    start: nanos(&span["startTimeUnixNano"])?,
                    end: nanos(&span["endTimeUnixNano"])?,
                });
            }
        }
    }
    spans.sort_unstable_by(|left, right| left.id.cmp(&right.id));
    Ok(spans)
}

fn http_status(headers: &str) -> Option<u16> {
    headers.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let version = fields.next()?;
        let code = fields.next()?;
        if !version.starts_with("HTTP/")
            || code.len() != 3
            || !code.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        code.parse().ok()
    })
}

pub fn compare(request: &Value) -> io::Result<Value> {
    let id = text(request, "trace_id")?;
    if id.is_empty() {
        return Err(invalid("Missing expected Tempo trace ID"));
    }
    let epoch_nanos = |field: &str| {
        request[field]
            .as_u64()
            .and_then(|seconds| seconds.checked_mul(1_000_000_000))
            .ok_or_else(|| invalid("Invalid Tempo lookup time bounds"))
    };
    let start = epoch_nanos("start")?;
    let end = epoch_nanos("end")?;
    if start > end {
        return Err(invalid("Reversed Tempo lookup time bounds"));
    }
    let queries = list(request.get("queries"))?;
    if queries.len() != 4 {
        return Err(invalid("Expected four Tempo lookup responses"));
    }
    let mut observed = Vec::with_capacity(4);
    for query in queries {
        let exit = query["exit"]
            .as_i64()
            .ok_or_else(|| invalid("Invalid Tempo lookup exit status"))?;
        let headers = text(query, "headers")?;
        let body = text(query, "body")?;
        let spans = if exit == 0 {
            project(body)?
        } else {
            Vec::new()
        };
        observed.push((exit, http_status(headers), body, spans));
    }
    let baseline = &observed[0].3;
    let expected = baseline.len() == 3
        && baseline.windows(2).all(|pair| pair[0].id != pair[1].id)
        && baseline.iter().all(|span| {
            !span.id.is_empty()
                && span.trace == id
                && start <= span.start
                && span.start <= span.end
                && span.end <= end
        });
    let passed = expected
        && observed.iter().all(|(exit, status, _, spans)| {
            *exit == 0 && *status == Some(200) && spans == baseline
        });
    let summaries: Vec<_> = observed
        .iter()
        .map(|(_, status, body, spans)| {
            json!({
                "http_status": status,
                "span_count": spans.len(),
                "body_bytes": body.len(),
                "body_sha256": format!("{:x}", Sha256::digest(body.as_bytes())),
                "matches_unfiltered_v1": spans == baseline,
            })
        })
        .collect();
    Ok(json!({
        "baseline_contains_three_expected_id_spans_inside_bounds": expected,
        "equivalent_lookup_passed": passed,
        "queries": summaries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(ids: [&str; 3]) -> Value {
        let spans: Vec<_> = ids
            .iter()
            .map(|id| {
                json!({
                    "spanId": id, "traceId":"trace-id", "name":"operation",
                    "startTimeUnixNano":"1000000000", "endTimeUnixNano":1000000100u64,
                })
            })
            .collect();
        let baseline = json!({"batches":[{"scopeSpans":[{"spans":spans}]}]});
        let second = json!({"trace":{"resourceSpans":[{"scopeSpans":[{"spans":spans}]}]}});
        let first = json!({"exit":0,"headers":"  HTTP/1.1 200 OK\n","body":baseline.to_string()});
        let v2 = json!({"exit":0,"headers":"  HTTP/1.1 200 OK\n","body":second.to_string()});
        json!({"trace_id":"trace-id","start":1,"end":2,
               "queries":[&first,&first,&v2,&v2]})
    }

    #[test]
    fn accepts_both_envelopes_and_checks_each_lookup() {
        let mut input = request(["c", "a", "b"]);
        let accepted = compare(&input).unwrap();
        assert_eq!(accepted["equivalent_lookup_passed"], true);
        assert_eq!(accepted["queries"][0]["span_count"], 3);
        input["queries"][3] = json!({"exit":1,"headers":"HTTP/1.1 404 Not Found","body":""});
        let refused = compare(&input).unwrap();
        assert_eq!(refused["equivalent_lookup_passed"], false);
        assert_eq!(refused["queries"][3]["http_status"], 404);
        assert_eq!(refused["queries"][3]["span_count"], 0);
    }

    #[test]
    fn three_duplicate_span_ids_do_not_establish_a_baseline() {
        let verdict = compare(&request(["a", "a", "a"])).unwrap();
        assert_eq!(
            verdict["baseline_contains_three_expected_id_spans_inside_bounds"],
            false
        );
        assert_eq!(verdict["equivalent_lookup_passed"], false);
    }

    #[test]
    fn malformed_success_and_invalid_bounds_fail_closed() {
        let mut input = request(["a", "b", "c"]);
        input["queries"][0]["body"] = json!("truncated json");
        assert!(compare(&input).is_err());
        input = request(["a", "b", "c"]);
        input["end"] = json!(0);
        assert!(compare(&input).is_err());
        input["end"] = json!(u64::MAX);
        assert!(compare(&input).is_err());
    }
}

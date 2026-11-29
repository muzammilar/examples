package main

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"math"
	"net/http"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"
)

var httpClient = &http.Client{Timeout: 10 * time.Second, Transport: &http.Transport{Proxy: nil, MaxIdleConns: 8, MaxIdleConnsPerHost: 4, IdleConnTimeout: 30 * time.Second}, CheckRedirect: func(_ *http.Request, _ []*http.Request) error {
	return fmt.Errorf("redirects are outside the fixed local endpoint contract")
}}

func request(method, url string, body []byte) ([]byte, error) {
	// Endpoints are fixed, local Compose service names; no public fallbacks.
	if !strings.HasPrefix(url, "http://controller:9000/") && !strings.HasPrefix(url, "http://broker:8099/") {
		return nil, fmt.Errorf("unexpected endpoint")
	}
	req, err := http.NewRequestWithContext(context.Background(), method, url, bytes.NewReader(body))
	if err != nil {
		return nil, err
	}
	req.Header.Set("Content-Type", "application/json")
	response, err := httpClient.Do(req)
	if err != nil {
		return nil, err
	}
	defer response.Body.Close()
	data, err := io.ReadAll(io.LimitReader(response.Body, 256<<20))
	if err != nil {
		return nil, err
	}
	if response.StatusCode < 200 || response.StatusCode >= 300 {
		return nil, fmt.Errorf("HTTP %d: %.500s", response.StatusCode, data)
	}
	return data, nil
}

type QueryResult struct {
	ResultTable struct {
		Rows [][]json.RawMessage `json:"rows"`
	} `json:"resultTable"`
	Exceptions          []json.RawMessage `json:"exceptions"`
	NumServersQueried   int               `json:"numServersQueried"`
	NumServersResponded int               `json:"numServersResponded"`
	NumDocsScanned      int64             `json:"numDocsScanned"`
	TimeUsedMS          int64             `json:"timeUsedMs"`
}

func (r QueryResult) complete() error {
	if len(r.Exceptions) > 0 {
		return fmt.Errorf("native exceptions: %.500s", r.Exceptions)
	}
	if r.NumServersQueried < 1 || r.NumServersResponded != r.NumServersQueried {
		return fmt.Errorf("incomplete native response: %d/%d servers responded", r.NumServersResponded, r.NumServersQueried)
	}
	return nil
}

func query(f Fixture) (map[int64]Event, QueryResult, error) { return queryWhere(f, "") }
func queryWhere(f Fixture, where string) (map[int64]Event, QueryResult, error) {
	var result QueryResult
	body, _ := json.Marshal(map[string]string{"sql": fmt.Sprintf("SELECT order_id, customer_id, version, cents, status, body, time_ms FROM %s %s LIMIT 1000001", f.Table, where), "queryOptions": "timeoutMs=5000"})
	data, err := request("POST", "http://broker:8099/query/sql", body)
	if err != nil {
		return nil, result, err
	}
	if err = json.Unmarshal(data, &result); err != nil {
		return nil, result, err
	}
	if err := result.complete(); err != nil {
		return nil, result, err
	}
	out := make(map[int64]Event, len(result.ResultTable.Rows))
	for _, row := range result.ResultTable.Rows {
		if len(row) != 7 {
			return nil, result, fmt.Errorf("wrong projection width")
		}
		var e Event
		fields := []any{&e.OrderID, &e.CustomerID, &e.Version, &e.Cents, &e.Status, &e.Body, &e.TimeMS}
		for i, field := range fields {
			if err = json.Unmarshal(row[i], field); err != nil {
				return nil, result, err
			}
		}
		if _, exists := out[e.OrderID]; exists {
			return nil, result, fmt.Errorf("duplicate visible primary key %d", e.OrderID)
		}
		out[e.OrderID] = e
	}
	result.ResultTable.Rows = nil
	return out, result, nil
}
func inspect(f Fixture, actual, expected map[int64]Event, final bool) (int, error) {
	lag := 0
	for id, got := range actual {
		if id < 0 || id >= int64(f.Rows) || got.Version < 1 || got.Version > 3 {
			return lag, fmt.Errorf("row outside source domain: order %d version %d", id, got.Version)
		}
		// Versions share immutable fields. Source ACKs supply the witnessed body;
		// an as-yet unacknowledged in-flight key uses its deterministic fixture.
		want, exists := expected[id]
		if !exists {
			want = events(f, id)[0]
		}
		want.Version = got.Version
		want.TimeMS = f.TimeMS + int64(got.Version)
		want.Status = "created"
		if got.Version == 2 {
			want.Status = "shipping"
		} else if got.Version == 3 {
			want.Status = "delivered"
		}
		if got != want {
			return lag, fmt.Errorf("wrong body at order %d version %d", id, got.Version)
		}
	}
	for id, want := range expected {
		got, exists := actual[id]
		if !exists || got.Version < want.Version {
			lag++
			continue
		}
		if got.Version == want.Version && got != want {
			return lag, fmt.Errorf("wrong body at order %d version %d", id, want.Version)
		}
		if final && got != want {
			return lag, fmt.Errorf("unexpected newer body at %d", id)
		}
	}
	if final {
		for id := range actual {
			if _, exists := expected[id]; !exists {
				return lag, fmt.Errorf("unexpected stored key %d", id)
			}
		}
	}
	return lag, nil
}
func summarize(values []int64) map[string]any {
	if len(values) == 0 {
		return map[string]any{"count": 0}
	}
	sort.Slice(values, func(i, j int) bool { return values[i] < values[j] })
	percentile := func(p float64) int64 {
		return values[max(0, min(int(math.Ceil(float64(len(values))*p))-1, len(values)-1))]
	}
	return map[string]any{"count": len(values), "min": values[0], "max": values[len(values)-1], "p50": percentile(.50), "p95": percentile(.95), "p99": percentile(.99), "p999": percentile(.999)}
}
func verify(f Fixture) error {
	var offset int64
	expected := map[int64]Event{}
	err := consume(filepath.Join(f.directory(), "producer.jsonl"), &offset, func(r Record) { update(expected, r) })
	if err != nil {
		return err
	}
	if len(expected) != f.Rows {
		return fmt.Errorf("source ACK set has %d entities, expected %d", len(expected), f.Rows)
	}
	deadline := time.Now().Add(120 * time.Second)
	started := time.Now()
	var timings []int64
	for {
		begin := time.Now()
		actual, native, err := query(f)
		timings = append(timings, time.Since(begin).Nanoseconds())
		if err == nil {
			lag, wrong := inspect(f, actual, expected, true)
			if wrong != nil {
				return wrong
			}
			if lag == 0 {
				return save(filepath.Join(f.directory(), fmt.Sprintf("verify-%d.json", time.Now().UnixNano())), map[string]any{"passed": true, "entities": len(expected), "stored": len(actual), "missing": 0, "mismatch": 0, "elapsed_s": time.Since(started).Seconds(), "query_latency_ns": summarize(timings), "native": native, "cache_scope": "Fresh process, existing backend caches; physical cold not established"})
			}
		}
		if time.Now().After(deadline) {
			return fmt.Errorf("bounded reconciliation failed: last query error: %v", err)
		}
		time.Sleep(time.Second)
	}
}
func watch(f Fixture) error {
	var offset int64
	expected := map[int64]Event{}
	log, err := os.OpenFile(filepath.Join(f.directory(), "live-reader.jsonl"), os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0644)
	if err != nil {
		return err
	}
	defer log.Close()
	for {
		if _, err = os.Stat(filepath.Join(f.directory(), "stop-reader")); err == nil {
			return log.Sync()
		}
		err := consume(filepath.Join(f.directory(), "producer.jsonl"), &offset, func(r Record) { update(expected, r) })
		if err != nil {
			return err
		}
		began := time.Now()
		actual, native, queryErr := query(f)
		row := map[string]any{"at_ns": time.Now().UnixNano(), "query_ns": time.Since(began).Nanoseconds(), "expected": len(expected), "native": native}
		if queryErr != nil {
			row["result"] = "fail"
			row["error"] = queryErr.Error()
		} else {
			lag, wrong := inspect(f, actual, expected, false)
			if wrong != nil {
				return wrong
			}
			row["result"] = "ok"
			row["lagging_entities"] = lag
			row["stored"] = len(actual)
			if len(expected) > 0 && lag == 0 {
				path := filepath.Join(f.directory(), "reader-ready.json")
				if _, err = os.Stat(path); os.IsNotExist(err) {
					if err = save(path, map[string]any{"at_ns": time.Now().UnixNano()}); err != nil {
						return err
					}
				}
			}
		}
		if err = json.NewEncoder(log).Encode(row); err != nil {
			return err
		}
		if err = log.Sync(); err != nil {
			return err
		}
		time.Sleep(500 * time.Millisecond)
	}
}

func benchmark(f Fixture) error {
	var offset int64
	all := map[int64]Event{}
	err := consume(filepath.Join(f.directory(), "producer.jsonl"), &offset, func(r Record) { update(all, r) })
	if err != nil {
		return err
	}
	var passes []map[string]any
	for pass := 0; pass < 2; pass++ {
		var durations []int64
		for customer := 0; customer < 20; customer++ {
			expected := map[int64]Event{}
			for id, event := range all {
				if event.CustomerID == customer {
					expected[id] = event
				}
			}
			began := time.Now()
			actual, _, err := queryWhere(f, fmt.Sprintf("WHERE customer_id = %d", customer))
			durations = append(durations, time.Since(began).Nanoseconds())
			if err != nil {
				return err
			}
			lag, err := inspect(f, actual, expected, true)
			if err != nil {
				return err
			}
			if lag != 0 {
				return fmt.Errorf("filtered query missed %d acknowledged rows", lag)
			}
		}
		passes = append(passes, map[string]any{"pass": pass, "queries": 20, "latency_ns": summarize(durations)})
	}
	return save(filepath.Join(f.directory(), fmt.Sprintf("filtered-queries-%d.json", time.Now().UnixNano())), map[string]any{"passed": true, "passes": passes, "cache_scope": "First/repeated customer filter parameters on an already queried backend; no physical cold read or sustained throughput claim"})
}

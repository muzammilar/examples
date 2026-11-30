package main

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"math"
	"net/http"
	"sort"
	"strings"
	"time"
)

var httpClient = &http.Client{Timeout: 10 * time.Second, Transport: &http.Transport{Proxy: nil, MaxIdleConns: 8, MaxIdleConnsPerHost: 4, IdleConnTimeout: 30 * time.Second}, CheckRedirect: func(_ *http.Request, _ []*http.Request) error {
	return fmt.Errorf("redirects are outside the fixed local endpoint contract")
}}

const maxQueryResponseBytes = 16 << 20

func request(method, url string, body []byte) ([]byte, error) {
	return requestContext(context.Background(), method, url, body, 256<<20)
}

func requestContext(ctx context.Context, method, url string, body []byte, limit int64) ([]byte, error) {
	// Endpoints are fixed, local Compose service names; no public fallbacks.
	if !strings.HasPrefix(url, "http://controller:9000/") && !strings.HasPrefix(url, "http://broker:8099/") {
		return nil, fmt.Errorf("unexpected endpoint")
	}
	req, err := http.NewRequestWithContext(ctx, method, url, bytes.NewReader(body))
	if err != nil {
		return nil, err
	}
	req.Header.Set("Content-Type", "application/json")
	response, err := httpClient.Do(req)
	if err != nil {
		return nil, err
	}
	defer response.Body.Close()
	if response.StatusCode < 200 || response.StatusCode >= 300 {
		data, err := io.ReadAll(io.LimitReader(response.Body, 500))
		if err != nil {
			return nil, err
		}
		return nil, fmt.Errorf("HTTP %d: %.500s", response.StatusCode, data)
	}
	return readResponse(response.Body, limit)
}

func readResponse(body io.Reader, limit int64) ([]byte, error) {
	data, err := io.ReadAll(io.LimitReader(body, limit+1))
	if err != nil {
		return nil, err
	}
	if int64(len(data)) > limit {
		return nil, fmt.Errorf("HTTP response exceeds %d bytes", limit)
	}
	return data, nil
}

type QueryResult struct {
	ResultTable struct {
		Rows [][]json.RawMessage `json:"rows"`
	} `json:"resultTable"`
	Exceptions          []json.RawMessage `json:"exceptions"`
	PartialResult       bool              `json:"partialResult,omitempty"`
	NumRowsResultSet    *int              `json:"numRowsResultSet,omitempty"`
	NumServersQueried   int               `json:"numServersQueried"`
	NumServersResponded int               `json:"numServersResponded"`
	NumDocsScanned      int64             `json:"numDocsScanned"`
	TimeUsedMS          int64             `json:"timeUsedMs"`
}

func (r QueryResult) complete() error {
	if len(r.Exceptions) > 0 {
		return fmt.Errorf("native exceptions: %.500s", r.Exceptions)
	}
	if r.PartialResult {
		return fmt.Errorf("native response marked partial")
	}
	if r.NumServersQueried < 1 || r.NumServersResponded != r.NumServersQueried {
		return fmt.Errorf("incomplete native response: %d/%d servers responded", r.NumServersResponded, r.NumServersQueried)
	}
	return nil
}

// An invalid row is a correctness failure even if the next request succeeds.
type rowMismatch struct{ error }

func queryWhere(ctx context.Context, f Fixture, where string, maxRows int) (map[int64]Event, QueryResult, error) {
	var result QueryResult
	body, _ := json.Marshal(map[string]string{
		"sql":          fmt.Sprintf("SELECT order_id, customer_id, version, cents, status, body, time_ms FROM %s%s LIMIT %d", f.Table, where, maxRows+1),
		"queryOptions": "timeoutMs=5000",
	})
	data, err := requestContext(ctx, "POST", "http://broker:8099/query/sql", body, maxQueryResponseBytes)
	if err != nil {
		return nil, result, err
	}
	if err = json.Unmarshal(data, &result); err != nil {
		return nil, result, err
	}
	if err := result.complete(); err != nil {
		return nil, result, err
	}
	rows := result.ResultTable.Rows
	result.ResultTable.Rows = nil
	if rows == nil || result.NumRowsResultSet != nil && *result.NumRowsResultSet != len(rows) {
		return nil, result, fmt.Errorf("native row array missing or inconsistent with declared size")
	}
	if len(rows) > maxRows {
		return nil, result, rowMismatch{fmt.Errorf("native selection exceeds %d possible rows (SQL limit %d)", maxRows, maxRows+1)}
	}
	out := make(map[int64]Event, len(rows))
	for _, row := range rows {
		if len(row) != 7 {
			return nil, result, rowMismatch{fmt.Errorf("wrong projection width: %d", len(row))}
		}
		var e Event
		fields := []any{&e.OrderID, &e.CustomerID, &e.Version, &e.Cents, &e.Status, &e.Body, &e.TimeMS}
		for i, field := range fields {
			if bytes.Equal(row[i], []byte("null")) {
				return nil, result, rowMismatch{fmt.Errorf("null projection field %d", i+1)}
			}
			if err = json.Unmarshal(row[i], field); err != nil {
				return nil, result, rowMismatch{fmt.Errorf("invalid projection field %d: %w", i+1, err)}
			}
		}
		if _, exists := out[e.OrderID]; exists {
			return nil, result, rowMismatch{fmt.Errorf("duplicate visible primary key %d", e.OrderID)}
		}
		out[e.OrderID] = e
	}
	return out, result, nil
}

// ACK bodies are validated against the fixture before their version is recorded.
// The same oracle checks a visible version that has not made it to the witness yet.
func caughtUp(f Fixture, got Event, expected []uint8, final bool) (bool, error) {
	id := got.OrderID
	if id < 0 || id >= int64(f.Rows) || got.Version < 1 || got.Version > 3 {
		return false, rowMismatch{fmt.Errorf("row outside source domain: order %d version %d", id, got.Version)}
	}
	if got != fixtureEvent(f, id, got.Version) {
		return false, rowMismatch{fmt.Errorf("wrong body at order %d version %d", id, got.Version)}
	}
	want := int(expected[id])
	if final && got.Version > want {
		return false, rowMismatch{fmt.Errorf("unexpected order %d version %d (acknowledged version %d)", id, got.Version, want)}
	}
	return want > 0 && got.Version >= want, nil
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

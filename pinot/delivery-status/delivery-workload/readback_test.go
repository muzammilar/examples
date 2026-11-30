package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"slices"
	"strings"
	"testing"
)

func mockQueries(t *testing.T, answer func(context.Context, string) (string, error)) {
	t.Helper()
	original := httpClient
	t.Cleanup(func() { httpClient = original })
	httpClient = &http.Client{Transport: roundTripFunc(func(req *http.Request) (*http.Response, error) {
		var payload struct{ SQL string }
		if err := json.NewDecoder(req.Body).Decode(&payload); err != nil {
			return nil, err
		}
		data, err := answer(req.Context(), payload.SQL)
		if err != nil {
			return nil, err
		}
		return &http.Response{StatusCode: http.StatusOK, Body: io.NopCloser(strings.NewReader(data))}, nil
	})}
}

func fields(e Event) []any {
	return []any{e.OrderID, e.CustomerID, e.Version, e.Cents, e.Status, e.Body, e.TimeMS}
}

func brokerRows(t *testing.T, rows ...[]any) string {
	t.Helper()
	if rows == nil {
		rows = [][]any{}
	}
	data, err := json.Marshal(map[string]any{
		"numServersQueried": 1, "numServersResponded": 1, "numRowsResultSet": len(rows),
		"resultTable": map[string]any{"rows": rows},
	})
	if err != nil {
		t.Fatal(err)
	}
	return string(data)
}

func TestReadbackVisitsEveryBoundedWindowAtMaximum(t *testing.T) {
	f := Fixture{Rows: 1_000_000, Table: "deliveries_1", TimeMS: 1000}
	want := acknowledgements{versions: make([]uint8, f.Rows), entities: 3}
	ids := []int{0, readbackPageRows, f.Rows - 1}
	for _, id := range ids {
		want.versions[id] = 3
	}
	var calls int
	mockQueries(t, func(_ context.Context, sql string) (string, error) {
		start, end := calls*16_384, min((calls+1)*16_384, f.Rows)
		calls++
		predicate := fmt.Sprintf("order_id >= %d AND order_id < %d", start, end)
		if start == 0 {
			predicate = "order_id < 16384"
		} else if end == f.Rows {
			predicate = "order_id >= 999424"
		}
		suffix := fmt.Sprintf("FROM deliveries_1 WHERE %s LIMIT %d", predicate, end-start+1)
		if !strings.HasSuffix(sql, suffix) {
			t.Fatalf("window %d: got %q, want suffix %q", calls, sql, suffix)
		}
		var rows [][]any
		for _, id := range ids {
			if start <= id && id < end {
				rows = append(rows, fields(fixtureEvent(f, int64(id), 3)))
			}
		}
		return brokerRows(t, rows...), nil
	})
	got, err := readback(context.Background(), f, want, true)
	if err != nil || calls != 62 || got.requests != 62 || got.pages != 62 || got.stored != 3 || got.lagging != 0 || got.native.NumServersResponded != 62 {
		t.Fatalf("incomplete sweep: %d calls, %+v, %v", calls, got, err)
	}
}

func TestReadbackRejectsWrongRowsAndCountsMissingVersions(t *testing.T) {
	f := Fixture{Rows: 3, Table: "deliveries_1", TimeMS: 1000}
	want := acknowledgements{versions: []uint8{3, 1, 3}, entities: f.Rows}
	row := func(id int64, version int) []any { return fields(fixtureEvent(f, id, version)) }
	nullKey := slices.Clone(row(0, 3))
	nullKey[0] = nil
	for _, tc := range []struct {
		name     string
		rows     [][]any
		lagging  int
		mismatch string
	}{
		{"exact", [][]any{row(2, 3), row(0, 3), row(1, 1)}, 0, ""},
		{"gap and stale", [][]any{row(2, 2), row(0, 3)}, 2, ""},
		{"duplicate replacing missing key", [][]any{row(0, 3), row(0, 3), row(2, 3)}, 0, "duplicate visible primary key"},
		{"cutoff sentinel", [][]any{row(0, 3), row(1, 1), row(2, 3), row(3, 3)}, 0, "exceeds 3 possible rows"},
		{"wrong key", [][]any{row(3, 3)}, 0, "outside window"},
		{"negative key", [][]any{row(-1, 3)}, 0, "outside window"},
		{"newer than acknowledged", [][]any{row(1, 2)}, 0, "acknowledged version 1"},
		{"null key cannot equal zero", [][]any{nullKey}, 0, "null projection field"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			mockQueries(t, func(_ context.Context, _ string) (string, error) { return brokerRows(t, tc.rows...), nil })
			got, err := readback(context.Background(), f, want, true)
			if tc.mismatch == "" {
				if err != nil || got.lagging != tc.lagging {
					t.Fatalf("wrong coverage: %+v, %v", got, err)
				}
				return
			}
			var mismatch rowMismatch
			if !errors.As(err, &mismatch) || !strings.Contains(err.Error(), tc.mismatch) {
				t.Fatalf("expected permanent %q mismatch, got %v", tc.mismatch, err)
			}
		})
	}
}

func TestReadbackCancellationCannotReturnCompletedSweep(t *testing.T) {
	f := Fixture{Rows: readbackPageRows + 1, Table: "deliveries_1"}
	want := acknowledgements{versions: make([]uint8, f.Rows)}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	calls := 0
	mockQueries(t, func(query context.Context, _ string) (string, error) {
		calls++
		if calls == 2 {
			cancel()
			return "", query.Err()
		}
		return brokerRows(t), nil
	})
	got, err := readback(ctx, f, want, true)
	if !errors.Is(err, context.Canceled) || calls != 2 || got.requests != 2 || got.pages != 1 {
		t.Fatalf("canceled sweep accepted: %d calls, %+v, %v", calls, got, err)
	}
}

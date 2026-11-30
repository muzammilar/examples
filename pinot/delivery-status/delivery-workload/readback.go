package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"time"
)

const (
	readbackPageRows = 16_384
	readbackMethod   = "primary-key-range-sweep"
)

type readbackResult struct {
	native   QueryResult
	requests int
	pages    int
	stored   int
	lagging  int
}

func orderWindow(start, end, rows int) string {
	// The edge windows also select out-of-domain keys so extra rows cannot
	// disappear from the verification. Each result is checked against its window.
	switch {
	case start == 0 && end == rows:
		return ""
	case start == 0:
		return fmt.Sprintf(" WHERE order_id < %d", end)
	case end == rows:
		return fmt.Sprintf(" WHERE order_id >= %d", start)
	default:
		return fmt.Sprintf(" WHERE order_id >= %d AND order_id < %d", start, end)
	}
}

func readback(ctx context.Context, f Fixture, expected acknowledgements, final bool) (readbackResult, error) {
	result := readbackResult{lagging: expected.entities}
	for start := 0; start < f.Rows; start += readbackPageRows {
		if err := ctx.Err(); err != nil {
			return result, err
		}
		end := min(start+readbackPageRows, f.Rows)
		result.requests++
		actual, native, err := queryWhere(ctx, f, orderWindow(start, end, f.Rows), end-start)
		result.native.NumServersQueried += native.NumServersQueried
		result.native.NumServersResponded += native.NumServersResponded
		result.native.NumDocsScanned += native.NumDocsScanned
		result.native.TimeUsedMS += native.TimeUsedMS
		if err != nil {
			result.native.PartialResult = native.PartialResult
			result.native.Exceptions = native.Exceptions
			return result, fmt.Errorf("read orders [%d, %d): %w", start, end, err)
		}
		for id, got := range actual {
			if id < int64(start) || id >= int64(end) {
				return result, rowMismatch{fmt.Errorf("order %d outside window [%d, %d)", id, start, end)}
			}
			current, err := caughtUp(f, got, expected.versions, final)
			if err != nil {
				return result, err
			}
			if current {
				result.lagging--
			}
		}
		result.pages++
		result.stored += len(actual)
	}
	return result, ctx.Err()
}

func verify(f Fixture) error {
	var expected acknowledgements
	if err := expected.read(f, filepath.Join(f.directory(), "producer.jsonl")); err != nil {
		return err
	}
	if expected.entities != f.Rows {
		return fmt.Errorf("source ACK set has %d entities, expected %d", expected.entities, f.Rows)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 120*time.Second)
	defer cancel()
	started := time.Now()
	var timings []int64
	requests := 0
	for {
		begin := time.Now()
		result, err := readback(ctx, f, expected, true)
		requests += result.requests
		timings = append(timings, time.Since(begin).Nanoseconds())
		var mismatch rowMismatch
		if errors.As(err, &mismatch) {
			return err
		}
		if err == nil && result.lagging == 0 {
			return save(filepath.Join(f.directory(), fmt.Sprintf("verify-%d.json", time.Now().UnixNano())), map[string]any{
				"passed": true, "entities": expected.entities, "stored": result.stored, "missing": 0, "mismatch": 0,
				"elapsed_s": time.Since(started).Seconds(), "sweep_latency_ns": summarize(timings),
				"readback_method": readbackMethod, "broker_requests": requests,
				"readback_pages": result.pages, "native": result.native,
				"cache_scope": "Fresh process, existing backend caches; physical cold not established",
			})
		}
		select {
		case <-ctx.Done():
			return fmt.Errorf("bounded reconciliation failed with %d entities unverified in the last sweep: %v (%w)", result.lagging, err, ctx.Err())
		case <-time.After(time.Second):
		}
	}
}

func watch(f Fixture) error {
	var expected acknowledgements
	log, err := os.OpenFile(filepath.Join(f.directory(), "live-reader.jsonl"), os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0644)
	if err != nil {
		return err
	}
	defer log.Close()
	encoder := json.NewEncoder(log)
	for {
		if _, err = os.Stat(filepath.Join(f.directory(), "stop-reader")); err == nil {
			return log.Sync()
		} else if !os.IsNotExist(err) {
			return err
		}
		if err := expected.read(f, filepath.Join(f.directory(), "producer.jsonl")); err != nil {
			return err
		}
		began := time.Now()
		// Leave room for the Helm controller's 120 s reader shutdown deadline.
		ctx, cancel := context.WithTimeout(context.Background(), 100*time.Second)
		result, queryErr := readback(ctx, f, expected, false)
		cancel()
		row := map[string]any{
			"at_ns": time.Now().UnixNano(), "sweep_ns": time.Since(began).Nanoseconds(),
			"readback_method": readbackMethod, "broker_requests": result.requests, "readback_pages": result.pages,
			"expected": expected.entities, "native": result.native,
		}
		var mismatch rowMismatch
		if errors.As(queryErr, &mismatch) {
			return queryErr
		}
		if queryErr != nil {
			row["result"] = "fail"
			row["error"] = queryErr.Error()
		} else {
			row["result"] = "ok"
			row["lagging_entities"] = result.lagging
			row["stored"] = result.stored
			if expected.entities > 0 && result.lagging == 0 {
				path := filepath.Join(f.directory(), "reader-ready.json")
				if _, err = os.Stat(path); os.IsNotExist(err) {
					if err = save(path, map[string]any{"at_ns": time.Now().UnixNano()}); err != nil {
						return err
					}
				} else if err != nil {
					return err
				}
			}
		}
		if err = encoder.Encode(row); err != nil {
			return err
		}
		if err = log.Sync(); err != nil {
			return err
		}
		time.Sleep(500 * time.Millisecond)
	}
}

func benchmark(f Fixture) error {
	var expected acknowledgements
	if err := expected.read(f, filepath.Join(f.directory(), "producer.jsonl")); err != nil {
		return err
	}
	var passes []map[string]any
	for pass := 0; pass < 2; pass++ {
		var durations []int64
		for customer := 0; customer < 20; customer++ {
			acknowledged, possible := 0, 0
			for id := customer; id < f.Rows; id += deliveryCustomers {
				possible++
				if expected.versions[id] != 0 {
					acknowledged++
				}
			}
			began := time.Now()
			actual, _, err := queryWhere(context.Background(), f, fmt.Sprintf(" WHERE customer_id = %d", customer), possible)
			durations = append(durations, time.Since(began).Nanoseconds())
			if err != nil {
				return err
			}
			for _, got := range actual {
				if got.CustomerID != customer {
					return fmt.Errorf("order %d outside customer filter %d", got.OrderID, customer)
				}
				current, err := caughtUp(f, got, expected.versions, true)
				if err != nil {
					return err
				}
				if current {
					acknowledged--
				}
			}
			if acknowledged != 0 {
				return fmt.Errorf("filtered query missed %d acknowledged rows", acknowledged)
			}
		}
		passes = append(passes, map[string]any{"pass": pass, "queries": 20, "latency_ns": summarize(durations)})
	}
	return save(filepath.Join(f.directory(), fmt.Sprintf("filtered-queries-%d.json", time.Now().UnixNano())), map[string]any{"passed": true, "passes": passes, "cache_scope": "First/repeated customer filter parameters on an already queried backend; no physical cold read or sustained throughput claim"})
}

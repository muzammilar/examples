package main

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"time"

	"github.com/twmb/franz-go/pkg/kgo"
)

func boundedEnv(name string, fallback, low, high int) (int, error) {
	value := os.Getenv(name)
	if value == "" {
		return fallback, nil
	}
	n, err := strconv.Atoi(value)
	if err != nil || n < low || n > high {
		return 0, fmt.Errorf("%s must be %d..%d", name, low, high)
	}
	return n, nil
}

// ProduceSync returns callback order, which can differ between partitions.
func acknowledgedEvents(results kgo.ProduceResults, eventsByRecord map[*kgo.Record]Event) ([]Event, error) {
	var accepted []Event
	var failed error
	for _, result := range results {
		event, exists := eventsByRecord[result.Record]
		if !exists {
			return accepted, fmt.Errorf("produce result references an unknown source record")
		}
		if result.Err != nil {
			failed = result.Err
		} else {
			accepted = append(accepted, event)
		}
	}
	return accepted, failed
}

func produce(f Fixture) error {
	batchRows, err := boundedEnv("PRODUCER_BATCH_ROWS", 128, 1, 2048)
	if err != nil {
		return err
	}
	pauseMS, err := boundedEnv("PRODUCER_PAUSE_MS", 10, 0, 1000)
	if err != nil {
		return err
	}
	client, err := kgo.NewClient(kgo.SeedBrokers("kafka:9092"), kgo.RecordPartitioner(kgo.ManualPartitioner()), kgo.RequiredAcks(kgo.AllISRAcks()), kgo.ProducerLinger(5*time.Millisecond), kgo.RecordDeliveryTimeout(20*time.Second), kgo.RequestTimeoutOverhead(5*time.Second), kgo.MaxBufferedRecords(8192))
	if err != nil {
		return err
	}
	defer client.Close()
	journal, err := os.OpenFile(filepath.Join(f.directory(), "producer.jsonl"), os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0644)
	if err != nil {
		return err
	}
	defer journal.Close()
	start := time.Now()
	durations := make([]int64, 0)
	acknowledged := 0
	for base := 0; base < f.Rows; base += batchRows {
		var batch []Event
		var records []*kgo.Record
		eventsByRecord := make(map[*kgo.Record]Event)
		for id := base; id < min(base+batchRows, f.Rows); id++ {
			for _, event := range events(f, int64(id)) {
				body, err := json.Marshal(event)
				if err != nil {
					return err
				}
				batch = append(batch, event)
				record := &kgo.Record{Topic: f.Topic, Partition: int32(id % 3), Key: []byte(fmt.Sprint(id)), Value: body}
				records = append(records, record)
				eventsByRecord[record] = event
			}
		}
		if err = appendRecord(journal, Record{Outcome: "invoked", Events: batch}); err != nil {
			return err
		}
		began := time.Now()
		ctx, cancel := context.WithTimeout(context.Background(), 25*time.Second)
		results := client.ProduceSync(ctx, records...)
		cancel()
		accepted, failed := acknowledgedEvents(results, eventsByRecord)
		elapsed := time.Since(began).Nanoseconds()
		durations = append(durations, elapsed)
		if len(accepted) > 0 {
			if err = appendRecord(journal, Record{Outcome: "ack", ElapsedNS: elapsed, Events: accepted}); err != nil {
				return err
			}
			acknowledged += len(accepted)
		}
		if failed != nil {
			_ = appendRecord(journal, Record{Outcome: "ambiguous", Error: failed.Error()})
			return fmt.Errorf("publication has ambiguous outcomes: %w", failed)
		}
		if base == 0 {
			if err = save(filepath.Join(f.directory(), "producer-ready.json"), map[string]int{"acknowledged": acknowledged}); err != nil {
				return err
			}
			deadline := time.Now().Add(120 * time.Second)
			for {
				if _, err = os.Stat(filepath.Join(f.directory(), "release-producer")); err == nil {
					break
				}
				if !os.IsNotExist(err) {
					return err
				}
				if time.Now().After(deadline) {
					return fmt.Errorf("producer release deadline")
				}
				time.Sleep(50 * time.Millisecond)
			}
		}
		time.Sleep(time.Duration(pauseMS) * time.Millisecond)
	}
	return save(filepath.Join(f.directory(), "producer-done.json"), map[string]any{"acknowledged_events": acknowledged, "entities": f.Rows, "duration_s_including_gate": time.Since(start).Seconds(), "batch_entities": batchRows, "inter_batch_pause_ms": pauseMS, "native_batch_latency_ns": summarize(durations)})
}

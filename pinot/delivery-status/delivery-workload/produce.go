package main

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"time"

	"github.com/twmb/franz-go/pkg/kgo"
)

func produce(f Fixture) error {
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
	for base := 0; base < f.Rows; base += 128 {
		var batch []Event
		var records []*kgo.Record
		for id := base; id < min(base+128, f.Rows); id++ {
			for _, event := range events(f, int64(id)) {
				body, err := json.Marshal(event)
				if err != nil {
					return err
				}
				batch = append(batch, event)
				records = append(records, &kgo.Record{Topic: f.Topic, Partition: int32(id % 3), Key: []byte(fmt.Sprint(id)), Value: body})
			}
		}
		if err = appendRecord(journal, Record{Outcome: "invoked", Events: batch}); err != nil {
			return err
		}
		began := time.Now()
		ctx, cancel := context.WithTimeout(context.Background(), 25*time.Second)
		results := client.ProduceSync(ctx, records...)
		cancel()
		var accepted []Event
		var failed error
		for i, result := range results {
			if result.Err != nil {
				failed = result.Err
			} else {
				accepted = append(accepted, batch[i])
			}
		}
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
		time.Sleep(10 * time.Millisecond)
	}
	return save(filepath.Join(f.directory(), "producer-done.json"), map[string]any{"acknowledged_events": acknowledged, "entities": f.Rows, "duration_s_including_gate": time.Since(start).Seconds(), "native_batch_latency_ns": summarize(durations)})
}

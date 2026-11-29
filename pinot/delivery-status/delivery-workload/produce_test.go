package main

import (
	"errors"
	"testing"

	"github.com/twmb/franz-go/pkg/kgo"
)

func TestAcknowledgementsFollowReturnedRecordsAcrossPartitions(t *testing.T) {
	first, second, third := &kgo.Record{Partition: 0}, &kgo.Record{Partition: 1}, &kgo.Record{Partition: 2}
	events := map[*kgo.Record]Event{
		first:  {OrderID: 10, Version: 3},
		second: {OrderID: 11, Version: 3},
		third:  {OrderID: 12, Version: 3},
	}
	failed := errors.New("partition response lost")
	results := kgo.ProduceResults{{Record: third}, {Record: first, Err: failed}, {Record: second}}
	accepted, err := acknowledgedEvents(results, events)
	if !errors.Is(err, failed) || len(accepted) != 2 || accepted[0] != events[third] || accepted[1] != events[second] {
		t.Fatalf("misattributed ACKs: %+v, %v", accepted, err)
	}
}

func TestProducerBatchBounds(t *testing.T) {
	for _, value := range []string{"0", "-1", "2049", "invalid"} {
		t.Setenv("PRODUCER_BATCH_ROWS", value)
		if _, err := boundedEnv("PRODUCER_BATCH_ROWS", 128, 1, 2048); err == nil {
			t.Fatalf("accepted invalid batch size %q", value)
		}
	}
	t.Setenv("PRODUCER_BATCH_ROWS", "1")
	if got, err := boundedEnv("PRODUCER_BATCH_ROWS", 128, 1, 2048); err != nil || got != 1 {
		t.Fatalf("single-entity batching: got %d, %v", got, err)
	}
}

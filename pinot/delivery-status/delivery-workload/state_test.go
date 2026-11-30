package main

import (
	"encoding/json"
	"os"
	"path/filepath"
	"testing"
)

func TestPartialAcknowledgementIsNotAccepted(t *testing.T) {
	path := filepath.Join(t.TempDir(), "journal")
	if err := os.WriteFile(path, []byte(`{"outcome":"ack","events":[]}`), 0600); err != nil {
		t.Fatal(err)
	}
	var offset int64
	rows := 0
	receive := func(Record) error { rows++; return nil }
	err := consume(path, &offset, receive)
	if err != nil || rows != 0 || offset != 0 {
		t.Fatalf("partial accepted: %v %d %d", err, rows, offset)
	}
	file, err := os.OpenFile(path, os.O_APPEND|os.O_WRONLY, 0600)
	if err != nil {
		t.Fatal(err)
	}
	if _, err = file.WriteString("\n"); err != nil {
		t.Fatal(err)
	}
	if err = file.Close(); err != nil {
		t.Fatal(err)
	}
	err = consume(path, &offset, receive)
	if err != nil || rows != 1 {
		t.Fatalf("complete tail lost: %v %d", err, rows)
	}
}
func TestWrongBodyCannotPassAsIngestionLag(t *testing.T) {
	f := Fixture{Rows: 10, TimeMS: 1000}
	want := events(f, 7)[1]
	expected := make([]uint8, f.Rows)
	expected[7] = uint8(want.Version)
	got := want
	got.Body = "bad"
	if _, err := caughtUp(f, got, expected, false); err == nil {
		t.Fatal("wrong body accepted")
	}
	got = events(f, 7)[2]
	if current, err := caughtUp(f, got, expected, false); err != nil || current {
		t.Fatalf("permitted lag misclassified: current=%v, %v", current, err)
	}
}

func TestCompactACKsRejectCorruptionBeforeDiscardingBodies(t *testing.T) {
	f := Fixture{Rows: 10, TimeMS: 1000}
	path := filepath.Join(t.TempDir(), "journal")
	file, err := os.Create(path)
	if err != nil {
		t.Fatal(err)
	}
	defer file.Close()
	enc := json.NewEncoder(file)
	batch := events(f, 7)
	if err := enc.Encode(Record{Outcome: "ack", Events: batch[:]}); err != nil {
		t.Fatal(err)
	}
	var a acknowledgements
	if err := a.read(f, path); err != nil || a.entities != 1 || a.versions[7] != 3 {
		t.Fatalf("highest acknowledged version lost: %+v, %v", a, err)
	}
	batch[2].Body = "corruption in an older ACK"
	if err := enc.Encode(Record{Outcome: "ack", Events: batch[2:3]}); err != nil {
		t.Fatal(err)
	}
	if err := a.read(f, path); err == nil {
		t.Fatal("invalid ACK disappeared when compacted")
	}
}

func TestSmallSampleTailIncludesMaximum(t *testing.T) {
	got := summarize([]int64{1, 2, 999})
	if got["p99"] != int64(999) || got["p999"] != int64(999) {
		t.Fatalf("tail rank drops the outlier: %v", got)
	}
}

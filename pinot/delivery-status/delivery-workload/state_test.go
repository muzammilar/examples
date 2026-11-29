package main

import (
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
	receive := func(Record) { rows++ }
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
	got := want
	got.Body = "bad"
	if _, err := inspect(f, map[int64]Event{7: got}, map[int64]Event{7: want}, false); err == nil {
		t.Fatal("wrong body accepted")
	}
	got = events(f, 7)[2]
	if lag, err := inspect(f, map[int64]Event{7: got}, map[int64]Event{7: want}, false); err != nil || lag != 1 {
		t.Fatalf("permitted lag misclassified: %v %d", err, lag)
	}
}

func TestSmallSampleTailIncludesMaximum(t *testing.T) {
	got := summarize([]int64{1, 2, 999})
	if got["p99"] != int64(999) || got["p999"] != int64(999) {
		t.Fatalf("tail rank drops the outlier: %v", got)
	}
}

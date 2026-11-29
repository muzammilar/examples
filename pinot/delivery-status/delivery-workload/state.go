package main

import (
	"bufio"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"
)

type Fixture struct {
	Run    string `json:"run"`
	Rows   int    `json:"rows"`
	Table  string `json:"table"`
	Topic  string `json:"topic"`
	TimeMS int64  `json:"time_ms"`
}
type Event struct {
	OrderID    int64  `json:"order_id"`
	CustomerID int    `json:"customer_id"`
	Version    int    `json:"version"`
	Cents      int64  `json:"cents"`
	Status     string `json:"status"`
	Body       string `json:"body"`
	TimeMS     int64  `json:"time_ms"`
}
type Record struct {
	Outcome   string  `json:"outcome"`
	AtNS      int64   `json:"at_ns"`
	ElapsedNS int64   `json:"elapsed_ns"`
	Events    []Event `json:"events"`
	Error     string  `json:"error,omitempty"`
}

func (f Fixture) directory() string { return filepath.Join("/journal/cases", f.Run) }
func save(path string, value any) error {
	file, err := os.OpenFile(path, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0644)
	if err != nil {
		return err
	}
	defer file.Close()
	if err = json.NewEncoder(file).Encode(value); err != nil {
		return err
	}
	return file.Sync()
}
func load(run string) (Fixture, error) {
	var f Fixture
	if _, err := strconv.ParseInt(run, 10, 64); err != nil {
		return f, fmt.Errorf("invalid run: %w", err)
	}
	b, err := os.ReadFile(filepath.Join("/journal/cases", run, "fixture.json"))
	if err != nil {
		return f, err
	}
	err = json.Unmarshal(b, &f)
	if err != nil {
		return f, err
	}
	if f.Run != run || f.Rows < 1 || f.Rows > 1000000 {
		return f, fmt.Errorf("invalid fixture")
	}
	return f, nil
}
func events(f Fixture, id int64) []Event {
	body := strings.Repeat("delivery-event-", 18)
	if id%2 != 0 {
		sum := sha256.Sum256([]byte(fmt.Sprintf("seed=20261128;order=%d", id)))
		body = strings.Repeat(fmt.Sprintf("%x", sum), 4)
	}
	out := make([]Event, 0, 4)
	for _, v := range []int{1, 3, 2, 3} {
		status := "created"
		if v == 2 {
			status = "shipping"
		}
		if v == 3 {
			status = "delivered"
		}
		out = append(out, Event{id, int(id % 10000), v, 1000 + id*7, status, body, f.TimeMS + int64(v)})
	}
	return out
}
func appendRecord(file *os.File, r Record) error {
	r.AtNS = time.Now().UnixNano()
	if err := json.NewEncoder(file).Encode(r); err != nil {
		return err
	}
	return file.Sync()
}

// Only complete journal lines are acknowledgements. A partial tail is revisited.
func consume(path string, offset *int64, handle func(Record)) error {
	file, err := os.Open(path)
	if os.IsNotExist(err) {
		return nil
	}
	if err != nil {
		return err
	}
	defer file.Close()
	if _, err = file.Seek(*offset, io.SeekStart); err != nil {
		return err
	}
	reader := bufio.NewReader(file)
	for {
		line, err := reader.ReadBytes('\n')
		if err == io.EOF {
			return nil
		}
		if err != nil {
			return err
		}
		var row Record
		if err = json.Unmarshal(line, &row); err != nil {
			return err
		}
		handle(row)
		*offset += int64(len(line))
	}
}
func update(expected map[int64]Event, r Record) {
	if r.Outcome != "ack" {
		return
	}
	for _, e := range r.Events {
		old, exists := expected[e.OrderID]
		if !exists || e.Version > old.Version {
			expected[e.OrderID] = e
		}
	}
}

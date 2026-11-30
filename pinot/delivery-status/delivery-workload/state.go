package main

import (
	"bufio"
	"crypto/sha256"
	"encoding/hex"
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

const deliveryCustomers = 10_000

var repeatedBody = strings.Repeat("delivery-event-", 18)

func fixtureEvent(f Fixture, id int64, version int) Event {
	body := repeatedBody
	if id%2 != 0 {
		sum := sha256.Sum256(strconv.AppendInt([]byte("seed=20261128;order="), id, 10))
		body = strings.Repeat(hex.EncodeToString(sum[:]), 4)
	}
	return withVersion(f, Event{OrderID: id, CustomerID: int(id % deliveryCustomers), Cents: 1000 + id*7, Body: body}, version)
}

func withVersion(f Fixture, e Event, version int) Event {
	e.Version = version
	e.TimeMS = f.TimeMS + int64(version)
	e.Status = "created"
	switch version {
	case 2:
		e.Status = "shipping"
	case 3:
		e.Status = "delivered"
	}
	return e
}

func events(f Fixture, id int64) [4]Event {
	latest := fixtureEvent(f, id, 3)
	return [4]Event{withVersion(f, latest, 1), latest, withVersion(f, latest, 2), latest}
}
func appendRecord(file *os.File, r Record) error {
	r.AtNS = time.Now().UnixNano()
	if err := json.NewEncoder(file).Encode(r); err != nil {
		return err
	}
	return file.Sync()
}

// Only complete journal lines are acknowledgements. A partial tail is revisited.
func consume(path string, offset *int64, handle func(Record) error) error {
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
		if err = handle(row); err != nil {
			return err
		}
		*offset += int64(len(line))
	}
}

type acknowledgements struct {
	offset   int64
	versions []uint8
	entities int
}

func (a *acknowledgements) read(f Fixture, path string) error {
	if a.versions == nil {
		a.versions = make([]uint8, f.Rows)
	}
	return consume(path, &a.offset, func(r Record) error {
		if r.Outcome != "ack" {
			return nil
		}
		for _, e := range r.Events {
			if e.OrderID < 0 || e.OrderID >= int64(f.Rows) || e.Version < 1 || e.Version > 3 || e != fixtureEvent(f, e.OrderID, e.Version) {
				return fmt.Errorf("invalid source ACK at order %d version %d", e.OrderID, e.Version)
			}
			if a.versions[e.OrderID] == 0 {
				a.entities++
			}
			a.versions[e.OrderID] = max(a.versions[e.OrderID], uint8(e.Version))
		}
		return nil
	})
}

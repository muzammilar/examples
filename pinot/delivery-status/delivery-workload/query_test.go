package main

import (
	"encoding/json"
	"io"
	"net/http"
	"strings"
	"testing"
)

func TestLiveReadsValidateStaleAndNewerBodies(t *testing.T) {
	f := Fixture{Rows: 10, TimeMS: 1000}
	latest := events(f, 7)[1]
	expected := make([]uint8, f.Rows)
	expected[7] = uint8(latest.Version)
	stale := events(f, 7)[2]
	stale.Body = "corrupted stale value"
	if _, err := caughtUp(f, stale, expected, false); err == nil {
		t.Fatal("corrupt stale body was treated as allowed ingestion lag")
	}
	impossible := latest
	impossible.Version = 999
	if _, err := caughtUp(f, impossible, expected, false); err == nil {
		t.Fatal("impossible version was treated as a successful live read")
	}
	// Kafka can expose valid in-flight events before their ACK journal is read.
	expected[7] = 1
	if current, err := caughtUp(f, latest, expected, false); err != nil || !current {
		t.Fatalf("known valid in-flight version rejected: current=%v, %v", current, err)
	}
	inFlight := events(f, 8)[2]
	if current, err := caughtUp(f, inFlight, expected, false); err != nil || current {
		t.Fatalf("valid unacknowledged entity misclassified: current=%v, %v", current, err)
	}
	corrupt := inFlight
	corrupt.Cents++
	if _, err := caughtUp(f, corrupt, expected, false); err == nil {
		t.Fatal("unacknowledged in-flight corruption escaped fixture validation")
	}
}

func TestIncompleteNativeResponseCannotCountAsSuccessfulRead(t *testing.T) {
	for _, body := range []string{
		`{}`,
		`{"numServersQueried":3,"numServersResponded":2,"exceptions":[]}`,
		`{"numServersQueried":0,"numServersResponded":0,"exceptions":[]}`,
		`{"numServersQueried":1,"numServersResponded":1,"exceptions":[{"errorCode":1}]}`,
		`{"numServersQueried":1,"numServersResponded":1,"partialResult":true}`,
	} {
		var result QueryResult
		if err := json.Unmarshal([]byte(body), &result); err != nil {
			t.Fatal(err)
		}
		if result.complete() == nil {
			t.Fatalf("invalid native response accepted: %s", body)
		}
	}
	var valid QueryResult
	if err := json.Unmarshal([]byte(`{"numServersQueried":3,"numServersResponded":3}`), &valid); err != nil {
		t.Fatal(err)
	}
	if err := valid.complete(); err != nil {
		t.Fatal(err)
	}
}

func TestHTTPResponseRejectsDataAfterLimit(t *testing.T) {
	const exact = `{"ok":true}`
	if data, err := readResponse(strings.NewReader(exact), int64(len(exact))); err != nil || string(data) != exact {
		t.Fatalf("exact limit rejected: %q, %v", data, err)
	}
	if _, err := readResponse(strings.NewReader(exact+" "), int64(len(exact))); err == nil {
		t.Fatal("valid JSON prefix hid oversized response")
	}
}

type roundTripFunc func(*http.Request) (*http.Response, error)

func (f roundTripFunc) RoundTrip(r *http.Request) (*http.Response, error) { return f(r) }

func TestRedirectCannotEscapeLocalEndpointAllowlist(t *testing.T) {
	original := httpClient
	defer func() { httpClient = original }()
	calls := 0
	httpClient = &http.Client{CheckRedirect: original.CheckRedirect, Transport: roundTripFunc(func(r *http.Request) (*http.Response, error) {
		calls++
		status := http.StatusFound
		header := http.Header{"Location": []string{"http://outside.invalid/escaped"}}
		if calls > 1 {
			status = http.StatusOK
			header = http.Header{}
		}
		return &http.Response{StatusCode: status, Header: header, Body: io.NopCloser(strings.NewReader("{}")), Request: r}, nil
	})}
	if _, err := request("GET", "http://controller:9000/health", nil); err == nil {
		t.Fatal("redirect accepted")
	}
	if calls != 1 {
		t.Fatalf("redirect reached a second endpoint: %d calls", calls)
	}
}

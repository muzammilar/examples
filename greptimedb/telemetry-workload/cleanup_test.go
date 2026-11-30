package main

import (
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

type cleanupTransport func(*http.Request) (*http.Response, error)

func (transport cleanupTransport) RoundTrip(request *http.Request) (*http.Response, error) {
	return transport(request)
}

func TestDropPublishesLegacyAndOwnedReceipts(t *testing.T) {
	previousClient, previousResults, previousGreptime := httpClient, results, greptime
	t.Cleanup(func() { httpClient, results, greptime = previousClient, previousResults, previousGreptime })
	results = t.TempDir()
	greptime = "http://greptime:4000"
	t.Setenv("VM_QUERY", "http://victoria:8428")
	t.Setenv("VLOGS", "http://vlogs:9428")
	var failure, taskID string
	requests := 0
	httpClient = &http.Client{Transport: cleanupTransport(func(req *http.Request) (*http.Response, error) {
		requests++
		code, body := http.StatusOK, `{"code":0}`
		switch req.Method + " " + req.URL.Path {
		case "POST /v1/sql", "POST /api/v1/admin/tsdb/delete_series":
		case "GET /v1/pipelines/telemetry":
			code = http.StatusNotFound
		case "POST /delete/run_task":
			body = fmt.Sprintf(`{"task_id":%q}`, taskID)
		case "GET /delete/active_tasks":
			body = `[]`
			if failure != "" {
				code, body = http.StatusServiceUnavailable, failure
			}
		default:
			return nil, fmt.Errorf("unexpected cleanup request %s %s", req.Method, req.URL.Path)
		}
		return &http.Response{StatusCode: code, Body: io.NopCloser(strings.NewReader(body))}, nil
	})}
	path := filepath.Join(results, "cleanup.json")
	requireReceipt := func(expected string) {
		t.Helper()
		got, err := os.ReadFile(path)
		if err != nil || string(got) != expected {
			t.Fatalf("cleanup receipt %s, error %v; want %s", got, err, expected)
		}
	}
	rejectDrop := func(owner resultOwner, message string) {
		t.Helper()
		defer func() {
			if value := recover(); !strings.Contains(fmt.Sprint(value), message) {
				t.Errorf("cleanup error = %v, want %s", value, message)
			}
		}()
		drop(owner)
	}
	taskID = "legacy-task"
	drop(resultOwner{})
	const legacy = `{
  "greptime_tables_dropped": true,
  "victoria_series_deleted": true,
  "victorialogs_task_completed": "legacy-task"
}` + "\n"
	requireReceipt(legacy)
	taskID = "legacy-retry"
	drop(resultOwner{})
	requireReceipt(strings.Replace(legacy, "legacy-task", taskID, 1))

	owned, err := parseResultOwner("greptime-one", "daemon-a")
	if err != nil {
		t.Fatal(err)
	}
	taskID = "owned-task"
	drop(owned)
	const bound = `{
  "compose_project": "greptime-one",
  "docker_daemon_id": "daemon-a",
  "greptime_tables_dropped": true,
  "victoria_series_deleted": true,
  "victorialogs_task_completed": "owned-task"
}` + "\n"
	requireReceipt(bound)
	for _, candidate := range []resultOwner{
		{},
		{ComposeProject: "greptime-two", DockerDaemonID: "daemon-a"},
		{ComposeProject: "greptime-one", DockerDaemonID: "daemon-b"},
	} {
		before := requests
		rejectDrop(candidate, "different Compose project or Docker daemon")
		if requests != before {
			t.Errorf("foreign cleanup sent %d backend requests", requests-before)
		}
		requireReceipt(bound)
	}

	failure, taskID = "retained cleanup interrupted", "incomplete-task"
	rejectDrop(owned, failure)
	requireReceipt(bound)
	failure, taskID = "", "retry-task"
	drop(owned)
	requireReceipt(strings.Replace(bound, "owned-task", taskID, 1))
	entries, err := os.ReadDir(results)
	if err != nil || len(entries) != 1 {
		t.Fatalf("result directory has %d entries, error %v; want one receipt", len(entries), err)
	}
}

func TestResultOwnerRequiresBothIdentityValues(t *testing.T) {
	for _, args := range [][2]string{{"", ""}, {"greptime", ""}, {"", "daemon"}, {"two projects", "daemon"}, {"greptime", "daemon\nmore"}} {
		if _, err := parseResultOwner(args[0], args[1]); err == nil {
			t.Errorf("owned cleanup accepted %q", args)
		}
	}
}

func rejection(t *testing.T, message string, run func()) {
	t.Helper()
	defer func() {
		if value := recover(); !strings.Contains(fmt.Sprint(value), message) {
			t.Errorf("workload error = %v, want %s", value, message)
		}
	}()
	run()
}

func TestSeedPublishesOwnerBeforeBackendMutationAndCanRetryPendingWrite(t *testing.T) {
	priorClient, priorResults := httpClient, results
	t.Cleanup(func() { httpClient, results = priorClient, priorResults })
	owner := resultOwner{ComposeProject: "greptime-one", DockerDaemonID: "daemon-a"}
	for _, pending := range []string{
		"",
		`{"compose_`,
		`{"compose_project":"greptime-one","docker_daemon_id":"daemon-a"}`,
	} {
		results = t.TempDir()
		pendingPath := filepath.Join(results, ownerPending)
		if pending != "" {
			if err := os.WriteFile(pendingPath, []byte(pending), 0600); err != nil {
				t.Fatal(err)
			}
		}
		calls := 0
		httpClient = &http.Client{Transport: cleanupTransport(func(req *http.Request) (*http.Response, error) {
			calls++
			if present, err := checkResultsOwner(results, owner); err != nil || !present {
				t.Errorf("owner before %s = %v, %v", req.URL.Path, present, err)
			}
			if _, err := os.Lstat(pendingPath); !os.IsNotExist(err) {
				t.Errorf("pending owner exists before backend IO: %v", err)
			}
			return nil, fmt.Errorf("backend offline after owner publication")
		})}
		if pending != "" {
			rejection(t, "initialization is pending", func() { drop(owner) })
			rejection(t, "initialization is pending", func() { seed(resultOwner{}) })
			if strings.HasSuffix(pending, "}") {
				foreign := resultOwner{ComposeProject: "greptime-two", DockerDaemonID: "daemon-a"}
				rejection(t, "initialization is pending", func() { seed(foreign) })
				if current, err := os.ReadFile(pendingPath); err != nil || string(current) != pending {
					t.Fatalf("pending owner changed to %s, error %v", current, err)
				}
			}
			if calls != 0 {
				t.Fatalf("pending cleanup sent %d backend requests", calls)
			}
		}
		rejection(t, "backend offline after owner publication", func() { seed(owner) })
		if calls != 1 {
			t.Fatalf("seed sent %d backend requests before fault, want 1", calls)
		}
	}
}

func TestRetainedOwnerRejectsForeignSeedAndCleanupWithoutBackendCalls(t *testing.T) {
	priorClient, priorResults := httpClient, results
	t.Cleanup(func() { httpClient, results = priorClient, priorResults })
	results = t.TempDir()
	owner := resultOwner{ComposeProject: "greptime-one", DockerDaemonID: "daemon-a"}
	if err := bindResultsOwner(results, owner); err != nil {
		t.Fatal(err)
	}
	ownerPath := filepath.Join(results, ownerFile)
	sentinel, err := os.ReadFile(ownerPath)
	if err != nil {
		t.Fatal(err)
	}
	calls := 0
	httpClient = &http.Client{Transport: cleanupTransport(func(req *http.Request) (*http.Response, error) {
		calls++
		return nil, fmt.Errorf("unexpected backend call %s", req.URL.Path)
	})}
	for _, candidate := range []resultOwner{
		{},
		{ComposeProject: "greptime-two", DockerDaemonID: "daemon-a"},
		{ComposeProject: "greptime-one", DockerDaemonID: "daemon-b"},
	} {
		rejection(t, "results belong", func() { seed(candidate) })
		rejection(t, "results belong", func() { drop(candidate) })
	}
	if calls != 0 {
		t.Errorf("foreign operations sent %d backend requests", calls)
	}
	if current, err := os.ReadFile(ownerPath); err != nil || string(current) != string(sentinel) {
		t.Fatalf("owner changed to %s, error %v", current, err)
	}
}

func TestMalformedCleanupProofFailsBeforeSeedOrDrop(t *testing.T) {
	priorClient, priorResults := httpClient, results
	t.Cleanup(func() { httpClient, results = priorClient, priorResults })
	results = t.TempDir()
	calls := 0
	httpClient = &http.Client{Transport: cleanupTransport(func(req *http.Request) (*http.Response, error) {
		calls++
		return nil, fmt.Errorf("unexpected backend call %s", req.URL.Path)
	})}
	owner := resultOwner{ComposeProject: "greptime-one", DockerDaemonID: "daemon-a"}
	path := filepath.Join(results, "cleanup.json")
	for _, body := range []string{"null", "{}", `{"greptime_tables_dropped":false}`} {
		if err := os.WriteFile(path, []byte(body), 0600); err != nil {
			t.Fatal(err)
		}
		message := "does not prove workload removal"
		if body == "null" {
			message = "must be a JSON object"
		}
		rejection(t, message, func() { drop(owner) })
		rejection(t, message, func() { seed(owner) })
		if got, err := os.ReadFile(path); err != nil || string(got) != body {
			t.Fatalf("cleanup marker changed to %s, error %v", got, err)
		}
	}
	if calls != 0 {
		t.Errorf("invalid proof sent %d backend requests", calls)
	}
}

func TestRetainedHistoricalFixtureKeepsItsUnboundEvidence(t *testing.T) {
	priorClient, priorResults := httpClient, results
	t.Cleanup(func() { httpClient, results = priorClient, priorResults })
	results = t.TempDir()
	fixture := filepath.Join(results, "fixture.json")
	const sentinel = `{"series":1,"points":1,"logs":1,"start_ms":4}`
	if err := os.WriteFile(fixture, []byte(sentinel), 0644); err != nil {
		t.Fatal(err)
	}
	calls := 0
	httpClient = &http.Client{Transport: cleanupTransport(func(req *http.Request) (*http.Response, error) {
		calls++
		return nil, fmt.Errorf("unexpected backend call %s", req.URL.Path)
	})}
	owner := resultOwner{ComposeProject: "greptime-one", DockerDaemonID: "daemon-a"}
	rejection(t, "retained evidence", func() { seed(owner) })
	if calls != 0 {
		t.Errorf("retained seed sent %d backend requests", calls)
	}
	if current, err := os.ReadFile(fixture); err != nil || string(current) != sentinel {
		t.Fatalf("historical fixture changed to %s, error %v", current, err)
	}
	if _, err := os.Lstat(filepath.Join(results, ownerFile)); !os.IsNotExist(err) {
		t.Fatalf("historical fixture was bound to a new owner: %v", err)
	}
}

func TestOwnedSeedRejectsEvidenceLeftByAnInterruptedReseed(t *testing.T) {
	priorClient, priorResults := httpClient, results
	t.Cleanup(func() { httpClient, results = priorClient, priorResults })
	results = t.TempDir()
	owner := resultOwner{ComposeProject: "greptime-one", DockerDaemonID: "daemon-a"}
	if err := bindResultsOwner(results, owner); err != nil {
		t.Fatal(err)
	}
	const oldReport = `{"greptime/metrics":{"accepted":1}}`
	reportPath := filepath.Join(results, "ingest-benchmark.json")
	if err := os.WriteFile(reportPath, []byte(oldReport), 0644); err != nil {
		t.Fatal(err)
	}
	calls := 0
	httpClient = &http.Client{Transport: cleanupTransport(func(req *http.Request) (*http.Response, error) {
		calls++
		return nil, fmt.Errorf("unexpected backend call %s", req.URL.Path)
	})}
	rejection(t, "use make test", func() { seed(owner) })
	if calls != 0 {
		t.Errorf("partial reseed sent %d backend requests", calls)
	}
	if current, err := os.ReadFile(reportPath); err != nil || string(current) != oldReport {
		t.Fatalf("historical report changed to %s, error %v", current, err)
	}
}

package main

import (
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func faultFixture(t *testing.T, contents string) (string, *outageEvidence) {
	t.Helper()
	directory := t.TempDir()
	if err := os.WriteFile(filepath.Join(directory, "writer.jsonl"), []byte(contents), 0600); err != nil {
		t.Fatal(err)
	}
	previous := faultEvidenceKube
	t.Cleanup(func() { faultEvidenceKube = previous })
	return directory, &outageEvidence{Target: "om1", OriginalPodUID: "original-om1", ReplacementLeader: "om2", StartNS: time.Now().Add(-time.Second).UnixNano()}
}

func TestFailedControlReadStillRecordsProgressAndNativeDiagnosticErrorsBeforeRestore(t *testing.T) {
	directory, outage := faultFixture(t, "")
	faultEvidenceKube = func(args ...string) faultDiagnostic {
		return faultDiagnostic{Args: args, Error: "bounded diagnostic unavailable"}
	}
	primary := errors.New("control read failed during OM outage")
	restored := false
	err := retainFailedOutage(directory, outage, primary, func() error {
		var progress map[string]any
		if err := readJSON(filepath.Join(directory, "outage-progress.json"), &progress); err != nil {
			t.Fatal("restoration began before failed-case evidence was saved", err)
		}
		if progress["source_acks_during_outage"] != float64(0) || progress["original_pod_uid"] != "original-om1" {
			t.Fatalf("missing failed-case interval/count/identity: %v", progress)
		}
		if progress["return_requested_ns"].(float64) <= progress["outage_start_ns"].(float64) {
			t.Fatal("invalid outage observation interval")
		}
		restored = true
		return nil
	})
	if !errors.Is(err, primary) || !restored {
		t.Fatalf("original failure or restoration was lost: %v", err)
	}
	var diagnostics struct {
		Roles faultDiagnostic
		Logs  map[string]faultDiagnostic
	}
	if err := readJSON(filepath.Join(directory, "outage-native-diagnostics.json"), &diagnostics); err != nil {
		t.Fatal(err)
	}
	if diagnostics.Roles.Error == "" || diagnostics.Logs["gateway-0"].Error == "" {
		t.Fatal("unavailable native evidence was silently dropped")
	}
}

func TestOutageEvidenceKeepsNativeRolesBoundedLogsAndDurableACKCount(t *testing.T) {
	directory, outage := faultFixture(t, "")
	contents := []string{
		`{"outcome":"ack","at_ns":1}`,
		`{"outcome":"ambiguous","at_ns":` + intString(outage.StartNS+1) + `}`,
		`{"outcome":"ack","at_ns":` + intString(outage.StartNS+2) + `}`,
	}
	if err := os.WriteFile(filepath.Join(directory, "writer.jsonl"), []byte(strings.Join(contents, "\n")+"\n"+`{"outcome":"ack","at_ns":`+intString(outage.StartNS+3)+`}`), 0600); err != nil {
		t.Fatal(err)
	}
	queries := 0
	faultEvidenceKube = func(args ...string) faultDiagnostic {
		queries++
		result := faultDiagnostic{Args: args}
		switch args[0] {
		case "exec":
			result.Stdout = `[{"om2":{"serverRole":"LEADER"}},{"om3":{"serverRole":"FOLLOWER"}}]`
		case "get":
			result.Stdout = `{"metadata":{"name":"om2-0","uid":"native-leader-pod"}}`
		case "logs":
			joined := strings.Join(args, " ")
			for _, expected := range []string{"--tail=300", "--limit-bytes=262144", "--since-time=", "--timestamps=true"} {
				if !strings.Contains(joined, expected) {
					t.Errorf("unbounded or unlabelled log query: %v", args)
				}
			}
			result.Stdout = "native election/connection log"
		}
		return result
	}
	count, err := outage.record(directory)
	if err != nil || count != 1 {
		t.Fatalf("bad complete outage ACK inventory: %d %v", count, err)
	}
	var progress map[string]any
	if err := readJSON(filepath.Join(directory, "outage-progress.json"), &progress); err != nil {
		t.Fatal(err)
	}
	if progress["observed_leader"] != "om2" {
		t.Fatalf("native leader observation lost: %v", progress)
	}
	before := queries
	if count, err := outage.record(directory); err != nil || count != 1 || queries != before {
		t.Fatal("recorded evidence was overwritten or re-observed")
	}
}

func TestDiagnosticFailuresDoNotReplaceThePrimaryWorkloadFailure(t *testing.T) {
	directory, outage := faultFixture(t, "not-json\n")
	faultEvidenceKube = func(args ...string) faultDiagnostic { return faultDiagnostic{Args: args, Error: "timeout"} }
	primary := errors.New("control read failed")
	restored := false
	err := retainFailedOutage(directory, outage, primary, func() error { restored = true; return nil })
	if !errors.Is(err, primary) || !restored {
		t.Fatalf("primary failure lost: %v", err)
	}
	var progress map[string]any
	if err := readJSON(filepath.Join(directory, "outage-progress.json"), &progress); err != nil {
		t.Fatal(err)
	}
	if progress["source_ack_scan_error"] == nil {
		t.Fatal("invalid source evidence was hidden")
	}
}

func TestRestorationRequiresADifferentNativePodUID(t *testing.T) {
	for _, pair := range [][2]string{{"", "new"}, {"old", ""}, {"same", "same"}} {
		if verifyRestoredUID(pair[0], pair[1]) == nil {
			t.Fatalf("false restoration accepted: %v", pair)
		}
	}
	if err := verifyRestoredUID("old", "new"); err != nil {
		t.Fatal(err)
	}
	if _, err := podUID([]byte(`{"metadata":{"name":"another-pod","uid":"id"}}`), "om1-0"); err == nil {
		t.Fatal("wrong native Pod identity accepted")
	}
}

func intString(value int64) string {
	body, _ := json.Marshal(value)
	return string(body)
}

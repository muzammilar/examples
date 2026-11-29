package main

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"testing"
)

func TestResourceDeltaRequiresEpochAcrossEachCapture(t *testing.T) {
	old := json.RawMessage(`{"metadata":{"uid":"pod"},"status":{"containerStatuses":[{"containerID":"old","restartCount":0,"state":{"running":{"startedAt":"first"}}}]}}`)
	newEpoch := json.RawMessage(`{"metadata":{"uid":"pod"},"status":{"containerStatuses":[{"containerID":"new","restartCount":1,"state":{"running":{"startedAt":"second"}}}]}}`)
	before := actorCapture{Pod: old, PodAfter: old, CPU: "usage_usec 100\n", IO: "254:0 rbytes=100 wbytes=200 rios=1 wios=2\n"}
	after := actorCapture{Pod: old, PodAfter: old, CPU: "usage_usec 200\n", IO: "254:0 rbytes=200 wbytes=400 rios=2 wios=4\n"}
	good := resourceDifference(before, after, 1)
	if good["unavailable"] != nil || good["cpu_core_s"] != 0.0001 {
		t.Fatalf("valid native delta: %v", good)
	}
	after.PodAfter = newEpoch
	if resourceDifference(before, after, 1)["unavailable"] == nil {
		t.Fatal("restart during capture accepted despite positive counter values")
	}
	after.PodAfter = nil
	if resourceDifference(before, after, 1)["unavailable"] == nil {
		t.Fatal("historical missing epoch was fabricated")
	}
	after.PodAfter = old
	after.IO = "254:0 wbytes=400 rios=2 wios=4\n"
	if _, ok := resourceDifference(before, after, 1)["io.stat"].(map[string]string); !ok {
		t.Fatal("disappearing native counter treated as a valid delta")
	}
}

func qualifiedProfile(profile string, start int) []qualificationCase {
	cases := []qualificationCase{
		{Kind: "healthy", Control: true},
		{Kind: "om-failover"},
		{Kind: "datanode-loss"},
	}
	for _, payload := range []int{1024, 262144} {
		for range 3 {
			cases = append(cases, qualificationCase{Kind: "healthy", Objects: 128, Payload: payload})
		}
	}
	for i := range cases {
		cases[i].Run = fmt.Sprintf("run-%d", start+i)
		cases[i].Profile = profile
		cases[i].Passed, cases[i].Complete, cases[i].Trial = true, true, true
	}
	return cases
}

func TestQualificationSeparatesFixedProfileFromHistoricalFailure(t *testing.T) {
	cases := []qualificationCase{{Run: "run-1", Kind: "om-failover", Profile: "old/source", Complete: true}}
	cases = append(cases, qualifiedProfile("fixed/source", 10)...)
	got := qualification(cases)
	if got["qualified"] != true || got["historical_failed_cases"] != 1 || got["latest_executed_profile"] != "fixed/source" {
		t.Fatalf("historical failure concealed or fixed profile blocked: %v", got)
	}
	if got["profiles"].(map[string]any)["old/source"].(map[string]any)["qualified"] != false {
		t.Fatal("old failed profile qualified")
	}
}

func TestQualificationCannotBorrowOtherProfilesGates(t *testing.T) {
	cases := qualifiedProfile("old/source", 1)
	latest := qualifiedProfile("fixed/source", 20)
	for i := range latest {
		if latest[i].Kind == "om-failover" {
			latest[i].Trial = false
		}
	}
	cases = append(cases, latest...)
	if qualification(cases)["qualified"] != false {
		t.Fatal("borrowed old OM proof")
	}
}

func TestQualificationRequiresAllCasesAndMatrixRepeats(t *testing.T) {
	for _, test := range []struct {
		name  string
		alter func([]qualificationCase) []qualificationCase
	}{
		{"missing-repeat", func(c []qualificationCase) []qualificationCase { return c[:len(c)-1] }},
		{"failed", func(c []qualificationCase) []qualificationCase { c[1].Passed = false; return c }},
		{"incomplete", func(c []qualificationCase) []qualificationCase { c[1].Complete = false; return c }},
		{"missing-control", func(c []qualificationCase) []qualificationCase { c[0].Control = false; return c }},
		{"wrong-input", func(c []qualificationCase) []qualificationCase { c[8].Objects = 127; return c }},
	} {
		t.Run(test.name, func(t *testing.T) {
			if qualification(test.alter(qualifiedProfile("config/source", 10)))["qualified"] != false {
				t.Fatal("incomplete profile qualified")
			}
		})
	}
}

func TestQualificationUnknownNewestIdentityCannotUseOlderSuccess(t *testing.T) {
	cases := qualifiedProfile("known/source", 10)
	cases = append(cases, qualificationCase{Run: "run-100", Passed: true, Complete: true})
	got := qualification(cases)
	if got["qualified"] != false || got["latest_executed_profile"] != "" {
		t.Fatalf("invented newest provenance: %v", got)
	}
	if (executionIdentity{Configuration: "config"}).key() != "" {
		t.Fatal("partial identity treated as known")
	}
}

func TestQualificationAdditionalValidRepeatRemainsQualified(t *testing.T) {
	cases := qualifiedProfile("config/source", 10)
	extra := cases[8]
	extra.Run = "run-100"
	cases = append(cases, extra)
	if qualification(cases)["qualified"] != true {
		t.Fatal("additional valid repeat invalidated profile")
	}
}

func TestReportRetainsPreHeaderFailuresAndIncompleteCases(t *testing.T) {
	t.Chdir(t.TempDir())
	mustSave := func(path string, value any) {
		t.Helper()
		if err := os.MkdirAll(filepath.Dir(path), 0755); err != nil {
			t.Fatal(err)
		}
		if err := save(path, value); err != nil {
			t.Fatal(err)
		}
	}
	if err := os.MkdirAll("reports", 0755); err != nil {
		t.Fatal(err)
	}
	// First establish a complete, identified historical profile through report(),
	// rather than only exercising the qualification helper.
	historical := qualifiedProfile("config/source", 1)
	for _, c := range historical {
		directory := filepath.Join("results/retired/first/cases", c.Run)
		mustSave(filepath.Join(directory, "fixture.json"), map[string]any{"run": c.Run})
		mustSave(filepath.Join(directory, "case-status.json"), map[string]any{"passed": true, "kind": c.Kind})
		mustSave(filepath.Join(directory, "writer-done.json"), map[string]any{"acknowledged": 128, "duration_s_including_gate": 1})
		mustSave(filepath.Join(directory, "verify-1.json"), map[string]any{"checked": 128})
		mustSave("results/environment-"+c.Run+".json", executionIdentity{Configuration: "config", Source: "source"})
		mustSave("results/trial-"+c.Run+".json", map[string]any{"run": c.Run, "kind": c.Kind, "objects": c.Objects, "payload_bytes": c.Payload})
		if err := os.WriteFile("results/resources-"+c.Run+".jsonl", nil, 0644); err != nil {
			t.Fatal(err)
		}
	}
	if err := os.WriteFile("results/retired/first/control-case", []byte(historical[0].Run+"\n"), 0644); err != nil {
		t.Fatal(err)
	}
	if err := report(); err != nil {
		t.Fatal(err)
	}
	var initial map[string]any
	if err := readJSON("reports/QUALIFICATION.json", &initial); err != nil {
		t.Fatal(err)
	}
	if initial["qualified"] != true {
		t.Fatal("identified historical fixture did not qualify")
	}

	// A failure can occur after init but before environmentHeader finishes. A
	// process crash can additionally leave its fixture without a final status.
	mustSave("results/cases/run-100/fixture.json", map[string]any{"run": "run-100"})
	mustSave("results/cases/run-100/case-status.json", map[string]any{"passed": false, "kind": "healthy", "error": "environment capture failed"})
	mustSave("results/cases/run-101/fixture.json", map[string]any{"run": "run-101"})
	if err := report(); err != nil {
		t.Fatalf("pre-header case wedged report: %v", err)
	}
	var output map[string]any
	if err := readJSON("reports/QUALIFICATION.json", &output); err != nil {
		t.Fatal(err)
	}
	if output["qualified"] != false {
		t.Fatal("new unknown execution borrowed historical qualification")
	}
	statuses := output["all_case_statuses"].(map[string]any)
	if len(statuses) != len(historical)+2 {
		t.Fatalf("lost cases: %v", statuses)
	}
	for _, run := range []string{"run-100", "run-101"} {
		status := statuses[run].(map[string]any)
		if status["environment"].(map[string]any)["unavailable"] == nil {
			t.Fatalf("fabricated environment for %s", run)
		}
		if status["fixture.json"] == nil {
			t.Fatalf("lost fixture for %s", run)
		}
	}
	if statuses["run-100"].(map[string]any)["passed"] != false || statuses["run-101"].(map[string]any)["incomplete"] != true {
		t.Fatal("lost failure/incomplete status")
	}
	q := output["qualification"].(map[string]any)
	if q["historical_failed_cases"] != float64(1) || q["historical_incomplete_cases"] != float64(1) || q["unknown_identity_cases"] != float64(2) {
		t.Fatalf("wrong evidence counts: %v", q)
	}
	if q["profiles"].(map[string]any)["config/source"].(map[string]any)["qualified"] != true {
		t.Fatal("historical profile erased")
	}
	if err := os.WriteFile("results/environment-run-101.json", []byte("{broken"), 0644); err != nil {
		t.Fatal(err)
	}
	if err := report(); err == nil {
		t.Fatal("malformed existing header treated as missing")
	}
}

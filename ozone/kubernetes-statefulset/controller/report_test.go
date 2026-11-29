package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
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

// An opt-in regression uses the original ignored published report as an oracle.
// It never overwrites the report: compaction and parity checks happen in memory.
func TestPublishedReportCompactionParity(t *testing.T) {
	oracle := os.Getenv("OZONE_REPORT_ORACLE")
	if oracle == "" {
		t.Skip("set OZONE_REPORT_ORACLE to the preserved v1 report")
	}
	originalPath, err := filepath.Abs(oracle)
	if err != nil {
		t.Fatal(err)
	}
	example, err := filepath.Abs("..")
	if err != nil {
		t.Fatal(err)
	}
	t.Chdir(example)
	originalBytes, err := os.ReadFile(originalPath)
	if err != nil {
		t.Fatal(err)
	}
	decode := func(body []byte) map[string]any {
		t.Helper()
		var value map[string]any
		decoder := json.NewDecoder(bytes.NewReader(body))
		decoder.UseNumber()
		if err := decoder.Decode(&value); err != nil {
			t.Fatal(err)
		}
		return value
	}
	original := decode(originalBytes)
	compact := decode(originalBytes)
	cases, err := caseDirectories()
	if err != nil {
		t.Fatal(err)
	}
	if err := compactQualification(compact, cases); err != nil {
		t.Fatal(err)
	}
	assertSame := func(label string, a, b any) {
		t.Helper()
		if !reflect.DeepEqual(a, b) {
			t.Fatalf("measurement or evidence changed: %s", label)
		}
	}
	for _, key := range []string{"qualification", "qualified", "matrix", "limitations", "depth", "ozone"} {
		assertSame(key, original[key], compact[key])
	}
	oldCases := original["all_case_statuses"].(map[string]any)
	newCases := compact["all_case_statuses"].(map[string]any)
	if len(oldCases) != len(newCases) {
		t.Fatal("case history changed")
	}
	for run, value := range oldCases {
		old := value.(map[string]any)
		current := newCases[run].(map[string]any)
		for key, expected := range old {
			if key != "environment" {
				assertSame(run+"/"+key, expected, current[key])
			}
		}
		oldEnv := old["environment"].(map[string]any)
		observation := current["environment"].(map[string]any)
		if oldEnv["unavailable"] != nil {
			assertSame(run+"/environment", oldEnv, observation)
			continue
		}
		env := compact["environments"].(map[string]any)[observation["environment_ref"].(string)].(map[string]any)
		for key, expected := range oldEnv {
			switch key {
			case "nodes":
				nodes := expected.(map[string]any)["items"].([]any)
				normalized := env["nodes"].([]any)
				if len(nodes) != len(normalized) {
					t.Fatal("node topology lost")
				}
				for i, node := range nodes {
					n := node.(map[string]any)
					status := n["status"].(map[string]any)
					metadata := n["metadata"].(map[string]any)
					got := normalized[i].(map[string]any)
					for field, expected := range map[string]any{"name": metadata["name"], "labels": metadata["labels"], "spec": n["spec"], "capacity": status["capacity"], "allocatable": status["allocatable"], "node_info": status["nodeInfo"], "addresses": status["addresses"]} {
						assertSame(run+"/node/"+field, expected, got[field])
					}
				}
			case "execution_configuration":
				assertSame(run+"/config", expected, compact["configurations"].(map[string]any)[observation["configuration_sha256"].(string)])
			case "at_ns", "objects", "payload_bytes", "tunables_in_order_aio_filemax_kernel_df", "configuration_sha256", "workload_source_manifest_sha256":
				assertSame(run+"/"+key, expected, observation[key])
			default:
				assertSame(run+"/environment/"+key, expected, env[key])
			}
		}
		refs := current["raw_evidence"].(map[string]any)
		for name, value := range refs {
			ref := value.(map[string]any)
			actual, err := evidenceReference(ref["path"].(string))
			if err != nil {
				t.Fatal(err)
			}
			assertSame(run+"/"+name+"/sha256", ref["sha256"], actual["sha256"])
		}
		header := observation["raw_evidence"].(map[string]any)
		actual, err := evidenceReference(header["path"].(string))
		if err != nil {
			t.Fatal(err)
		}
		assertSame(run+"/header sha256", header["sha256"], actual["sha256"])
	}
	oldTrials := original["trials"].([]any)
	if len(oldTrials) != len(compact["trials"].([]string)) {
		t.Fatal("trial history changed")
	}
	for _, value := range oldTrials {
		old := value.(map[string]any)
		run := old["run"].(string)
		c := newCases[run].(map[string]any)
		trial := c["trial"].(map[string]any)
		for key, expected := range old {
			var actual any
			switch key {
			case "run":
				actual = run
			case "fixture", "writer-done", "outage-progress":
				actual = c[key+".json"]
			case "application_native_cgroups", "sampled_resources", "kind", "objects", "payload_bytes":
				actual = c[key]
			case "final_verification":
				actual = trial[key]
				if trial["final_verification_ref"] == "latest_readback" {
					actual = c["latest_readback"]
				}
			default:
				actual = trial[key]
			}
			assertSame(run+"/trial/"+key, expected, actual)
		}
	}
	compactBytes, err := json.MarshalIndent(compact, "", "  ")
	if err != nil {
		t.Fatal(err)
	}
	t.Logf("exact metric/evidence parity: %d -> %d bytes", len(originalBytes), len(compactBytes))
}

func TestCompactReportWithNoCompletedTrials(t *testing.T) {
	t.Chdir(t.TempDir())
	if err := os.MkdirAll("results/cases/run-1", 0755); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll("reports", 0755); err != nil {
		t.Fatal(err)
	}
	if err := save("results/cases/run-1/fixture.json", map[string]any{"run": "run-1"}); err != nil {
		t.Fatal(err)
	}
	if err := report(); err != nil {
		t.Fatal(err)
	}
	var result map[string]any
	if err := readJSON("reports/QUALIFICATION.json", &result); err != nil {
		t.Fatal(err)
	}
	if result["qualified"] != false || len(result["trials"].([]any)) != 0 {
		t.Fatalf("invalid empty-trial report: %v", result)
	}
}

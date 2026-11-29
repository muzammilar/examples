package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"testing"
	"time"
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
	// Kubernetes records workload container start/finish at whole-second precision.
	saveVerifier := func(name, run, phase string, second int64) string {
		t.Helper()
		stamp := time.Unix(second, 0).UTC().Format(time.RFC3339)
		exitCode := 0
		if phase != "Succeeded" {
			exitCode = 1
		}
		terminated := map[string]any{"exitCode": exitCode, "startedAt": stamp, "finishedAt": stamp}
		path := "results/" + name + ".json"
		mustSave(path, map[string]any{
			"metadata": map[string]any{"name": name},
			"spec":     map[string]any{"containers": []any{map[string]any{"name": "workload", "args": []string{"verify", run}}}},
			"status":   map[string]any{"phase": phase, "containerStatuses": []any{map[string]any{"name": "workload", "state": map[string]any{"terminated": terminated}}}},
		})
		return path
	}
	// First establish a complete, identified historical profile through report(),
	// rather than only exercising the qualification helper.
	historical := qualifiedProfile("config/source", 1)
	for i, c := range historical {
		if c.Objects == 0 {
			c.Objects, c.Payload = 16, 1024
		}
		directory := filepath.Join("results/retired/first/cases", c.Run)
		mustSave(filepath.Join(directory, "fixture.json"), map[string]any{"run": c.Run, "objects": c.Objects, "payload_bytes": c.Payload})
		mustSave(filepath.Join(directory, "case-status.json"), map[string]any{"passed": true, "kind": c.Kind})
		mustSave(filepath.Join(directory, "writer-done.json"), map[string]any{"attempted": c.Objects, "acknowledged": c.Objects, "ambiguous": 0, "duration_s_including_gate": 1})
		acks, size := c.Objects, c.Objects*c.Payload
		if c.Kind == "healthy" {
			mustSave(filepath.Join(directory, "multipart-done.json"), map[string]any{"objects": 2, "acknowledged_bytes": 64})
			acks, size = acks+2, size+64
		} else {
			target := "dn1"
			var protected *replicaProof
			if c.Kind == "om-failover" {
				target = "om1"
				mustSave(filepath.Join(directory, "replacement-om.json"), map[string]any{"original_target": target, "original_pod_uid": "old", "leader": "om2", "pod_uid": "other"})
			} else {
				protected = &replicaProof{ContainerID: 1, HealthyIDs: []string{"a", "b", "c"}, TargetUUID: "a"}
			}
			mustSave(filepath.Join(directory, "fault.json"), map[string]any{"target": target, "original_pod_uid": "old", "mechanism": "StatefulSet scale to zero with retained PVC", "protected": protected, "at_ns": 10})
			mustSave(filepath.Join(directory, "outage-progress.json"), map[string]any{"target": target, "original_pod_uid": "old", "source_acks_during_outage": 1, "replacement_leader_gate": "om2", "outage_start_ns": 20, "return_requested_ns": 30})
			mustSave(filepath.Join(directory, "fault-restoration.json"), map[string]any{"target": target, "original_pod_uid": "old", "new_pod_uid": "new", "replacement_verified": true, "at_ns": 40})
			if err := os.WriteFile(filepath.Join(directory, "writer.jsonl"), []byte("{\"outcome\":\"ack\",\"at_ns\":25}\n"), 0644); err != nil {
				t.Fatal(err)
			}
		}
		mustSave(filepath.Join(directory, "verify-1.json"), map[string]any{"passed": true, "acknowledged": acks, "acknowledged_bytes": size, "listed": acks, "ambiguous_present": 0, "missing": 0, "mismatch": 0})
		saveVerifier(fmt.Sprintf("object-%d", i+1), c.Run, "Succeeded", 0)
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
	// Incomplete restores may have valid JSON (or an older readback) and retain
	// the positive historical case status. Neither establishes a new verdict.
	directory := filepath.Join("results/retired/first/cases", historical[1].Run)
	requireUnqualified := func() {
		t.Helper()
		if err := report(); err != nil {
			t.Fatal(err)
		}
		var got struct {
			Qualified bool
			Cases     map[string]map[string]any `json:"all_case_statuses"`
		}
		if err := readJSON("reports/QUALIFICATION.json", &got); err != nil {
			t.Fatal(err)
		}
		c := got.Cases[historical[1].Run]
		if got.Qualified || c["passed"] != true || c["qualification_evidence_error"] == nil {
			t.Fatalf("unproven case qualified or historical status lost: qualified=%v, original=%v, reason=%v", got.Qualified, c["passed"], c["qualification_evidence_error"])
		}
	}
	for _, proof := range []map[string]any{
		{"checked": 16},
		{"passed": false, "acknowledged": 16, "acknowledged_bytes": 16 * 1024, "listed": 16, "ambiguous_present": 0, "missing": 0, "mismatch": 0},
		{"passed": true, "acknowledged": 15, "acknowledged_bytes": 16 * 1024, "listed": 16, "ambiguous_present": 0, "missing": 0, "mismatch": 0},
		{"passed": true, "acknowledged": 16, "acknowledged_bytes": 16 * 1024, "listed": 16, "ambiguous_present": 0, "missing": 0, "mismatch": 1},
	} {
		p := filepath.Join(directory, "verify-2.json")
		mustSave(p, proof)
		requireUnqualified()
		if err := os.Remove(p); err != nil {
			t.Fatal(err)
		}
	}
	for _, name := range []string{"verify-1.json", "fault-restoration.json", "replacement-om.json", "fixture.json", "writer.jsonl"} {
		path := filepath.Join(directory, name)
		if err := os.Rename(path, path+".missing"); err != nil {
			t.Fatal(err)
		}
		requireUnqualified()
		if err := os.WriteFile(path, []byte("{"), 0644); err != nil {
			t.Fatal(err)
		}
		requireUnqualified()
		if err := os.Rename(path+".missing", path); err != nil {
			t.Fatal(err)
		}
	}
	progressPath := filepath.Join(directory, "outage-progress.json")
	var progress map[string]any
	if err := readJSON(progressPath, &progress); err != nil {
		t.Fatal(err)
	}
	for key, invalid := range map[string]int{"source_acks_during_outage": 2, "outage_start_ns": 0, "return_requested_ns": 50} {
		before := progress[key]
		progress[key] = invalid
		if err := os.Remove(progressPath); err != nil {
			t.Fatal(err)
		}
		mustSave(progressPath, progress)
		requireUnqualified()
		progress[key] = before
	}
	if err := os.Remove(progressPath); err != nil {
		t.Fatal(err)
	}
	mustSave(progressPath, progress)
	run := historical[1].Run
	fixture := filepath.Join(directory, "fixture.json")
	if err := os.Remove(fixture); err != nil {
		t.Fatal(err)
	}
	for _, invalid := range []map[string]any{
		{"run": "another-run", "objects": 16, "payload_bytes": 1024},
		{"run": run, "objects": 17, "payload_bytes": 1024},
		{"run": run, "objects": 16, "payload_bytes": 512},
	} {
		mustSave(fixture, invalid)
		requireUnqualified()
		if err := os.Remove(fixture); err != nil {
			t.Fatal(err)
		}
	}
	mustSave(fixture, map[string]any{"run": run, "objects": 16, "payload_bytes": 1024})
	if err := os.Remove("results/object-2.json"); err != nil {
		t.Fatal(err)
	}
	requireUnqualified() // no captured verifier for this run
	saveVerifier("object-2", run, "Succeeded", 0)
	pod := saveVerifier("object-20", run, "Failed", 1)
	requireUnqualified()
	success := saveVerifier("object-21", run, "Succeeded", 2)
	requireUnqualified() // only the receipt from the original attempt survived
	if err := os.Remove(success); err != nil {
		t.Fatal(err)
	}
	if err := os.Remove(pod); err != nil {
		t.Fatal(err)
	}
	overlap := saveVerifier("object-22", run, "Succeeded", 0)
	requireUnqualified() // second-resolution intervals cannot distinguish these Pods
	if err := os.Remove(overlap); err != nil {
		t.Fatal(err)
	}
	// A changed Pod layout or command line still identifies a later attempt.
	for _, containers := range [][]map[string]any{
		{{"name": "sidecar"}, {"name": "workload", "args": []string{"verify", run}}},
		{{"name": "workload", "args": []string{"verify", run, "--unexpected"}}},
	} {
		path := "results/object-23.json"
		mustSave(path, map[string]any{
			"metadata": map[string]any{"name": "object-23"},
			"spec":     map[string]any{"containers": containers},
			"status":   map[string]any{"phase": "Failed"},
		})
		requireUnqualified()
		if err := os.Remove(path); err != nil {
			t.Fatal(err)
		}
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
	published, err := os.ReadFile("reports/QUALIFICATION.json")
	if err != nil {
		t.Fatal(err)
	}
	regenerated := filepath.Join(t.TempDir(), "qualification.json")
	if err := writeReport(regenerated); err != nil {
		t.Fatal(err)
	}
	fresh, err := os.ReadFile(regenerated)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(fresh, published) {
		t.Fatal("published report differs from the preserved raw results")
	}
	current := decode(published)
	for _, value := range current["all_case_statuses"].(map[string]any) {
		c := value.(map[string]any)
		delete(c, "qualification_verifier_pod") // v1 did not link the proving Pod
	}
	compactBytes, err := json.Marshal(compact)
	if err != nil {
		t.Fatal(err)
	}
	assertSame("published historical measurements", decode(compactBytes), current)
	t.Logf("exact historical metric/evidence parity: %d -> %d bytes", len(originalBytes), len(published))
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

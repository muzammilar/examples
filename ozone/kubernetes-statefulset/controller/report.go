package main

import (
	"bytes"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"sort"
	"strconv"
	"strings"
	"time"
)

type sampleStatistic struct {
	Count          int `json:"samples"`
	Min, Max, Mean float64
}

func (s *sampleStatistic) add(value float64) {
	if s.Count == 0 || value < s.Min {
		s.Min = value
	}
	if s.Count == 0 || value > s.Max {
		s.Max = value
	}
	s.Count++
	s.Mean += (value - s.Mean) / float64(s.Count)
}

func sampleSummary(path string) (map[string]any, error) {
	file, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	defer file.Close()
	actors := map[string]map[string]*sampleStatistic{}
	errors := 0
	decoder := json.NewDecoder(file)
	for {
		var row struct {
			Unavailable string
			Pods        []struct {
				PodRef     struct{ UID, Name string }
				Containers []struct {
					Name   string
					CPU    struct{ UsageNanoCores *float64 }
					Memory struct{ UsageBytes, WorkingSetBytes *float64 }
				}
				Network struct{ RxBytes, TxBytes *float64 }
			}
		}
		if err := decoder.Decode(&row); err == io.EOF {
			break
		} else if err != nil {
			return nil, err
		}
		if row.Unavailable != "" {
			errors++
		}
		for _, pod := range row.Pods {
			for _, container := range pod.Containers {
				key := pod.PodRef.Name + "/" + pod.PodRef.UID + "/" + container.Name
				if actors[key] == nil {
					actors[key] = map[string]*sampleStatistic{}
				}
				for name, value := range map[string]*float64{"cpu_pct_one_core": container.CPU.UsageNanoCores, "memory_bytes": container.Memory.UsageBytes, "working_set_bytes": container.Memory.WorkingSetBytes} {
					if value == nil {
						continue
					}
					v := *value
					if name == "cpu_pct_one_core" {
						v /= 1e7
					}
					if actors[key][name] == nil {
						actors[key][name] = &sampleStatistic{}
					}
					actors[key][name].add(v)
				}
			}
			key := pod.PodRef.Name + "/" + pod.PodRef.UID + "/pod-network"
			if actors[key] == nil {
				actors[key] = map[string]*sampleStatistic{}
			}
			for name, value := range map[string]*float64{"rx_lifetime_counter_bytes": pod.Network.RxBytes, "tx_lifetime_counter_bytes": pod.Network.TxBytes} {
				if value != nil {
					if actors[key][name] == nil {
						actors[key][name] = &sampleStatistic{}
					}
					actors[key][name].add(*value)
				}
			}
		}
	}
	return map[string]any{"actors": actors, "sampling_errors": errors, "scope": "Unweighted native kubelet sample mean/min/max, not synchronized aggregate peaks. Network fields are observed lifetime-counter ranges, not packet/device I/O latency."}, nil
}

type actorCapture struct {
	Pod        json.RawMessage `json:"pod"`
	PodAfter   json.RawMessage `json:"pod_after_capture"`
	CPU        string          `json:"cpu.stat"`
	IO         string          `json:"io.stat"`
	MemoryPeak string          `json:"memory.peak"`
	Allocated  string          `json:"allocated_kib"`
}
type capture struct {
	AtNS   int64                   `json:"at_ns"`
	Actors map[string]actorCapture `json:"actors"`
}
type trialReport struct {
	Run, Kind     string
	Objects       int
	Payload       int `json:"payload_bytes"`
	Before, After capture
}

func counterEpoch(body json.RawMessage) (string, error) {
	var pod struct {
		Metadata struct{ UID string }
		Status   struct {
			ContainerStatuses []struct {
				ContainerID  string
				RestartCount int
				State        struct{ Running struct{ StartedAt string } }
			}
		}
	}
	if err := json.Unmarshal(body, &pod); err != nil {
		return "", err
	}
	if pod.Metadata.UID == "" || len(pod.Status.ContainerStatuses) != 1 {
		return "", fmt.Errorf("missing container epoch")
	}
	c := pod.Status.ContainerStatuses[0]
	if c.ContainerID == "" || c.State.Running.StartedAt == "" {
		return "", fmt.Errorf("missing running-container epoch")
	}
	return fmt.Sprintf("%s/%s/%s/%d", pod.Metadata.UID, c.ContainerID, c.State.Running.StartedAt, c.RestartCount), nil
}

func numericFields(text string) (map[string]int64, error) {
	values := map[string]int64{}
	for _, line := range strings.Split(strings.TrimSpace(text), "\n") {
		if strings.TrimSpace(line) == "" {
			continue
		}
		fields := strings.Fields(line)
		if len(fields) == 2 && !strings.Contains(fields[1], "=") {
			n, err := strconv.ParseInt(fields[1], 10, 64)
			if err != nil {
				return nil, err
			}
			values[fields[0]] = n
		} else {
			for _, field := range fields[1:] {
				key, value, ok := strings.Cut(field, "=")
				if !ok {
					return nil, fmt.Errorf("invalid native counter")
				}
				n, err := strconv.ParseInt(value, 10, 64)
				if err != nil {
					return nil, err
				}
				// Retain device identity; summing stacked devices can double-count I/O.
				values[fields[0]+"/"+key] = n
			}
		}
	}
	return values, nil
}

func resourceDifference(before, after actorCapture, seconds float64) map[string]any {
	a, ae := counterEpoch(before.Pod)
	b, be := counterEpoch(after.Pod)
	aEnd, aEndErr := counterEpoch(before.PodAfter)
	bEnd, bEndErr := counterEpoch(after.PodAfter)
	if ae != nil || be != nil || aEndErr != nil || bEndErr != nil || a != aEnd || b != bEnd || a != b || seconds <= 0 {
		return map[string]any{"unavailable": "Container epoch absent/changed or invalid observation window"}
	}
	out := map[string]any{"observed_s": seconds, "container_epoch": a, "memory_peak_lifetime_bytes": strings.TrimSpace(after.MemoryPeak), "allocated_kib_before": strings.TrimSpace(before.Allocated), "allocated_kib_after": strings.TrimSpace(after.Allocated)}
	for name, pair := range map[string][2]string{"cpu.stat": {before.CPU, after.CPU}, "io.stat": {before.IO, after.IO}} {
		start, err := numericFields(pair[0])
		if err != nil {
			out[name] = map[string]string{"unavailable": err.Error()}
			continue
		}
		end, err := numericFields(pair[1])
		if err != nil {
			out[name] = map[string]string{"unavailable": err.Error()}
			continue
		}
		if len(start) == 0 || len(end) == 0 {
			out[name] = map[string]string{"unavailable": "No native counters exposed"}
			continue
		}
		if len(start) != len(end) {
			out[name] = map[string]string{"unavailable": "Counter set changed within observation"}
			continue
		}
		delta := map[string]int64{}
		valid := true
		for key, value := range end {
			previous, exists := start[key]
			if !exists || value < previous {
				valid = false
				break
			}
			delta[key] = value - previous
		}
		if !valid {
			out[name] = map[string]string{"unavailable": "Counter set changed or reset inside matching epoch"}
			continue
		}
		out[name] = delta
		if name == "cpu.stat" {
			if usec, ok := delta["usage_usec"]; ok {
				out["cpu_core_s"] = float64(usec) / 1e6
				out["mean_cpu_pct_one_core"] = float64(usec) / 1e6 / seconds * 100
			}
		}
		if name == "io.stat" {
			rates := map[string]float64{}
			for key, value := range delta {
				rates[key] = float64(value) / seconds
			}
			out["io_per_second_by_device"] = rates
		}
	}
	return out
}

func caseDirectories() (map[string]string, error) {
	roots := []string{"results/cases"}
	archived, err := filepath.Glob("results/retired/*/cases")
	if err != nil {
		return nil, err
	}
	roots = append(roots, archived...)
	cases := map[string]string{}
	for _, root := range roots {
		entries, err := os.ReadDir(root)
		if os.IsNotExist(err) {
			continue
		}
		if err != nil {
			return nil, err
		}
		for _, entry := range entries {
			name := entry.Name()
			if !entry.IsDir() || !strings.HasPrefix(name, "run-") {
				continue
			}
			if _, exists := cases[name]; exists {
				return nil, fmt.Errorf("duplicate historical run ID %s", name)
			}
			cases[name] = filepath.Join(root, name)
		}
	}
	return cases, nil
}

// Missing historical identities remain unknown: current source cannot establish
// which executable or deployed configuration produced an earlier observation.
type executionIdentity struct {
	Configuration string `json:"configuration_sha256"`
	Source        string `json:"workload_source_manifest_sha256"`
}

func (id executionIdentity) key() string {
	if id.Configuration == "" || id.Source == "" {
		return ""
	}
	return id.Configuration + "/" + id.Source
}

type qualificationCase struct {
	Run, Kind, Profile        string
	Passed, Complete, Control bool
	Objects, Payload          int
	Trial                     bool
	EvidenceError             string
}

type verifierExit struct {
	StartedAt, FinishedAt time.Time
	ExitCode              *int
}

type verifyAttempt struct {
	path, phase string
	sequence    uint64
	exit        *verifierExit
}

func (a verifyAttempt) contains(receipt time.Time) bool {
	// Both clocks belong to the workload node. Kubernetes serializes its
	// container timestamps to whole seconds; the receipt filename uses nanoseconds.
	second := receipt.Truncate(time.Second)
	return a.exit != nil && !a.exit.StartedAt.IsZero() && !a.exit.FinishedAt.IsZero() &&
		!second.Before(a.exit.StartedAt) && !second.After(a.exit.FinishedAt)
}

func capturedVerifiers() (map[string][]verifyAttempt, error) {
	paths, err := filepath.Glob("results/object-*.json")
	if err != nil {
		return nil, err
	}
	attempts := map[string][]verifyAttempt{}
	for _, path := range paths {
		var pod struct {
			Metadata struct{ Name string }
			Spec     struct {
				Containers []struct {
					Name string
					Args []string
				}
			}
			Status struct {
				Phase             string
				ContainerStatuses []struct {
					Name  string
					State struct{ Terminated *verifierExit }
				}
			}
		}
		if err := readJSON(path, &pod); err != nil {
			return nil, err
		}
		for _, container := range pod.Spec.Containers {
			args := container.Args
			if len(args) < 2 || args[0] != "verify" {
				continue
			}
			at, err := strconv.ParseUint(strings.TrimPrefix(pod.Metadata.Name, "object-"), 10, 64)
			if err != nil || filepath.Base(path) != pod.Metadata.Name+".json" {
				return nil, fmt.Errorf("invalid verifier Pod identity in %s", path)
			}
			// Preserve recognizable attempts even when their shape cannot prove success.
			attempt := verifyAttempt{path: path, phase: pod.Status.Phase, sequence: at}
			statuses := pod.Status.ContainerStatuses
			if len(pod.Spec.Containers) == 1 && len(args) == 2 && container.Name == "workload" &&
				len(statuses) == 1 && statuses[0].Name == "workload" {
				attempt.exit = statuses[0].State.Terminated
			}
			attempts[args[1]] = append(attempts[args[1]], attempt)
		}
	}
	for _, run := range attempts {
		sort.Slice(run, func(i, j int) bool { return run[i].sequence < run[j].sequence })
	}
	return attempts, nil
}

// Rust writes the receipt only after successful body/list verification. The
// Pod outcome alone cannot establish that an older retained receipt belongs to it.
func bindVerifier(attempts []verifyAttempt, readback string) (map[string]any, error) {
	if len(attempts) == 0 || readback == "" {
		return nil, fmt.Errorf("missing captured verifier or exact readback")
	}
	last := attempts[len(attempts)-1]
	if last.phase != "Succeeded" || last.exit == nil || last.exit.ExitCode == nil || *last.exit.ExitCode != 0 {
		return nil, fmt.Errorf("latest verifier %s lacks successful workload termination (phase %q)", last.path, last.phase)
	}
	name := filepath.Base(readback)
	ns, err := strconv.ParseInt(strings.TrimSuffix(strings.TrimPrefix(name, "verify-"), ".json"), 10, 64)
	written := time.Unix(0, ns)
	if err != nil || !last.contains(written) {
		return nil, fmt.Errorf("%s falls outside latest verifier %s", name, last.path)
	}
	for _, previous := range attempts[:len(attempts)-1] {
		if previous.contains(written) {
			return nil, fmt.Errorf("%s overlaps multiple verifier lifetimes", name)
		}
	}
	proof, err := evidenceReference(last.path)
	if err != nil {
		return nil, err
	}
	proof["readback"] = name
	return proof, nil
}

func checkCaseEvidence(dir, readback string, c qualificationCase) error {
	var fixture struct {
		Run     string
		Objects int
		Payload int `json:"payload_bytes"`
	}
	if err := readJSON(filepath.Join(dir, "fixture.json"), &fixture); err != nil {
		return err
	}
	if fixture.Run != c.Run || fixture.Objects != c.Objects || fixture.Payload != c.Payload {
		return fmt.Errorf("fixture run, object count or payload size differs from trial")
	}
	var done struct{ Attempted, Acknowledged, Ambiguous int }
	if err := readJSON(filepath.Join(dir, "writer-done.json"), &done); err != nil {
		return err
	}
	if c.Objects <= 0 || c.Payload <= 0 || done.Attempted != c.Objects ||
		done.Ambiguous < 0 || done.Acknowledged+done.Ambiguous != c.Objects ||
		done.Acknowledged*100 < c.Objects*95 {
		return fmt.Errorf("writer receipt differs from trial corpus")
	}
	objects, size := done.Acknowledged, int64(done.Acknowledged)*int64(c.Payload)
	if c.Kind == "healthy" {
		var multipart struct {
			Objects int
			Bytes   int64 `json:"acknowledged_bytes"`
		}
		if err := readJSON(filepath.Join(dir, "multipart-done.json"), &multipart); err != nil {
			return err
		}
		if multipart.Objects <= 0 || multipart.Bytes <= 0 || done.Ambiguous != 0 {
			return fmt.Errorf("incomplete healthy publication receipt")
		}
		objects += multipart.Objects
		size += multipart.Bytes
	}
	var proof struct {
		Passed               bool
		Acknowledged, Listed int
		Bytes                int64 `json:"acknowledged_bytes"`
		Ambiguous            *int  `json:"ambiguous_present"`
		Missing, Mismatch    *int
	}
	if readback == "" {
		return fmt.Errorf("missing exact readback")
	}
	if err := readJSON(readback, &proof); err != nil {
		return err
	}
	if !proof.Passed || proof.Missing == nil || *proof.Missing != 0 || proof.Mismatch == nil || *proof.Mismatch != 0 ||
		proof.Acknowledged != objects || proof.Bytes != size || proof.Ambiguous == nil ||
		*proof.Ambiguous < 0 || *proof.Ambiguous > done.Ambiguous || proof.Listed != objects+*proof.Ambiguous {
		return fmt.Errorf("exact readback did not reconcile the acknowledged corpus and listed objects")
	}
	if c.Kind == "healthy" {
		return nil
	}

	var fault struct {
		Target, Mechanism string
		AtNS              int64  `json:"at_ns"`
		Original          string `json:"original_pod_uid"`
		Protected         *replicaProof
	}
	var progress struct {
		Target   string
		Original string `json:"original_pod_uid"`
		Leader   string `json:"replacement_leader_gate"`
		ACKs     int    `json:"source_acks_during_outage"`
		StartNS  int64  `json:"outage_start_ns"`
		ReturnNS int64  `json:"return_requested_ns"`
	}
	var restored struct {
		Target   string
		Original string `json:"original_pod_uid"`
		New      string `json:"new_pod_uid"`
		Verified bool   `json:"replacement_verified"`
		AtNS     int64  `json:"at_ns"`
	}
	for _, file := range []struct {
		name   string
		record any
	}{{"fault.json", &fault}, {"outage-progress.json", &progress}, {"fault-restoration.json", &restored}} {
		if err := readJSON(filepath.Join(dir, file.name), file.record); err != nil {
			return err
		}
	}
	if fault.Target == "" || fault.Mechanism != "StatefulSet scale to zero with retained PVC" ||
		progress.Target != fault.Target || restored.Target != fault.Target ||
		progress.Original != fault.Original || restored.Original != fault.Original ||
		!restored.Verified || verifyRestoredUID(fault.Original, restored.New) != nil ||
		progress.ACKs <= 0 || progress.ACKs > done.Acknowledged {
		return fmt.Errorf("fault, live outage and restoration receipts disagree")
	}
	if fault.AtNS <= 0 || progress.StartNS < fault.AtNS || progress.ReturnNS <= progress.StartNS || restored.AtNS < progress.ReturnNS {
		return fmt.Errorf("outage interval is missing or inconsistent with fault injection and restoration")
	}
	acks, err := acknowledgedDuring(filepath.Join(dir, "writer.jsonl"), progress.StartNS, progress.ReturnNS)
	if err != nil {
		return err
	}
	if acks != progress.ACKs {
		return fmt.Errorf("outage receipt reports %d ACKs but writer journal records %d in the interval", progress.ACKs, acks)
	}
	switch c.Kind {
	case "om-failover":
		var om struct {
			Leader   string
			Original string `json:"original_pod_uid"`
			Target   string `json:"original_target"`
			Pod      string `json:"pod_uid"`
		}
		if err := readJSON(filepath.Join(dir, "replacement-om.json"), &om); err != nil {
			return err
		}
		if !strings.HasPrefix(fault.Target, "om") || om.Original != fault.Original || om.Target != fault.Target ||
			!strings.HasPrefix(om.Leader, "om") || om.Leader == fault.Target || om.Leader != progress.Leader ||
			verifyRestoredUID(fault.Original, om.Pod) != nil {
			return fmt.Errorf("replacement OM leader evidence disagrees with outage")
		}
	case "datanode-loss":
		p := fault.Protected
		if !strings.HasPrefix(fault.Target, "dn") || p == nil || p.ContainerID <= 0 || p.TargetUUID == "" ||
			len(p.HealthyIDs) != 3 || !slices.Contains(p.HealthyIDs, p.TargetUUID) {
			return fmt.Errorf("fault target lacks captured replica placement")
		}
		slices.Sort(p.HealthyIDs)
		if p.HealthyIDs[0] == "" || len(slices.Compact(p.HealthyIDs)) != 3 {
			return fmt.Errorf("fault target's three replica identities must be distinct and nonempty")
		}
	default:
		return fmt.Errorf("unknown qualification case %q", c.Kind)
	}
	return nil
}

func qualification(cases []qualificationCase) map[string]any {
	latest := ""
	latestRun := ""
	latestAt := uint64(0)
	for _, c := range cases {
		at, _ := strconv.ParseUint(strings.TrimPrefix(c.Run, "run-"), 10, 64)
		if at > latestAt {
			latestAt, latest, latestRun = at, c.Profile, c.Run
		}
	}
	failed, incomplete, unknown := 0, 0, 0
	profiles := map[string][]qualificationCase{}
	for _, c := range cases {
		if !c.Complete {
			incomplete++
		} else if !c.Passed {
			failed++
		}
		if c.Profile != "" {
			profiles[c.Profile] = append(profiles[c.Profile], c)
		} else {
			unknown++
		}
	}
	summaries := map[string]any{}
	qualified := false
	for key, items := range profiles {
		control, om, dn := false, false, false
		bad, evidenceGaps := 0, 0
		repeats := map[int]int{}
		runs := []string{}
		for _, c := range items {
			runs = append(runs, c.Run)
			if !c.Complete || !c.Passed {
				bad++
				continue
			}
			if !c.Trial {
				bad++
				continue
			}
			if c.EvidenceError != "" {
				// Keep the original scenario status. An unproven gate cannot
				// qualify a profile, even when another repeat succeeded.
				evidenceGaps++
				continue
			}
			switch c.Kind {
			case "healthy":
				if c.Control {
					control = true
				} else if c.Objects == 128 {
					repeats[c.Payload]++
				}
			case "om-failover":
				om = true
			case "datanode-loss":
				dn = true
			}
		}
		sort.Strings(runs)
		pass := bad == 0 && evidenceGaps == 0 && control && om && dn && repeats[1024] >= 3 && repeats[262144] >= 3
		summary := map[string]any{"qualified": pass, "runs": runs, "healthy_control": control, "om_failover": om, "datanode_loss": dn, "failed_or_incomplete_cases": bad, "matrix_repeats_by_payload_bytes": repeats}
		if evidenceGaps != 0 {
			summary["unproven_cases"] = evidenceGaps
		}
		summaries[key] = summary
		if key == latest {
			qualified = pass
		}
	}
	return map[string]any{"qualified": qualified, "latest_executed_profile": latest, "latest_executed_run": latestRun, "unknown_identity_cases": unknown, "profiles": summaries, "historical_failed_cases": failed, "historical_incomplete_cases": incomplete, "scope": "Qualification applies to the latest executed source/configuration profile and requires healthy control, OM and datanode fault gates, and at least three 128-object trials each at 1024 and 262144 bytes. Unknown historical identities are not reconstructed; historical failures remain visible and unchanged."}
}

func evidenceReference(path string) (map[string]any, error) {
	file, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	defer file.Close()
	hash := sha256.New()
	size, err := io.Copy(hash, file)
	if err != nil {
		return nil, err
	}
	return map[string]any{"path": filepath.ToSlash(path), "sha256": fmt.Sprintf("%x", hash.Sum(nil)), "bytes": size}, nil
}

func retainedJSON(body []byte) any {
	if !json.Valid(body) {
		return map[string]string{"unavailable": "Invalid JSON in retained evidence; see raw_evidence for the original bytes"}
	}
	return json.RawMessage(body)
}

// compactQualification removes duplicated presentation, not measurements. Raw
// evidence remains separately hash-addressed; identities are never reconstructed.
func compactQualification(output map[string]any, directories map[string]string) error {
	// Decode once to use the same JSON representation for raw messages and structs.
	body, err := json.Marshal(output)
	if err != nil {
		return err
	}
	var document map[string]any
	decoder := json.NewDecoder(bytes.NewReader(body))
	decoder.UseNumber()
	if err := decoder.Decode(&document); err != nil {
		return err
	}
	cases := document["all_case_statuses"].(map[string]any)
	environments, configurations := map[string]any{}, map[string]any{}
	for run, value := range cases {
		c := value.(map[string]any)
		environment := c["environment"].(map[string]any)
		if environment["unavailable"] == nil {
			header, err := evidenceReference("results/environment-" + run + ".json")
			if err != nil {
				return err
			}
			observation := map[string]any{"raw_evidence": header}
			for _, key := range []string{"at_ns", "objects", "payload_bytes", "tunables_in_order_aio_filemax_kernel_df", "configuration_sha256", "workload_source_manifest_sha256"} {
				if value, ok := environment[key]; ok {
					observation[key] = value
					delete(environment, key)
				}
			}
			if config, ok := environment["execution_configuration"]; ok {
				key, _ := observation["configuration_sha256"].(string)
				if key == "" {
					return fmt.Errorf("configuration without captured identity for %s", run)
				}
				if previous, found := configurations[key]; found && !reflect.DeepEqual(previous, config) {
					return fmt.Errorf("configuration identity collision for %s", run)
				}
				configurations[key] = config
				delete(environment, "execution_configuration")
			}
			if nodes, ok := environment["nodes"].(map[string]any); ok {
				var normalized []any
				items, _ := nodes["items"].([]any)
				for _, item := range items {
					node := item.(map[string]any)
					metadata, _ := node["metadata"].(map[string]any)
					status, _ := node["status"].(map[string]any)
					normalized = append(normalized, map[string]any{"name": metadata["name"], "labels": metadata["labels"], "spec": node["spec"], "capacity": status["capacity"], "allocatable": status["allocatable"], "node_info": status["nodeInfo"], "addresses": status["addresses"]})
				}
				environment["nodes"] = normalized
			}
			encoded, err := json.Marshal(environment)
			if err != nil {
				return err
			}
			key := fmt.Sprintf("%x", sha256.Sum256(encoded))
			environments[key] = environment
			observation["environment_ref"] = key
			if observation["configuration_sha256"] == nil || observation["workload_source_manifest_sha256"] == nil {
				observation["identity_unavailable"] = "Historical execution source/configuration not captured; not reconstructed"
			}
			c["environment"] = observation
		}
		files, err := filepath.Glob(filepath.Join(directories[run], "*"))
		if err != nil {
			return err
		}
		references := map[string]any{}
		for _, path := range files {
			info, err := os.Lstat(path)
			if err != nil {
				return err
			}
			if !info.Mode().IsRegular() {
				continue
			}
			ref, err := evidenceReference(path)
			if err != nil {
				return err
			}
			references[filepath.Base(path)] = ref
		}
		for _, path := range []string{"results/trial-" + run + ".json", "results/resources-" + run + ".jsonl"} {
			ref, err := evidenceReference(path)
			if os.IsNotExist(err) {
				continue
			}
			if err != nil {
				return err
			}
			references[filepath.Base(path)] = ref
		}
		c["raw_evidence"] = references
		for _, name := range []string{"fault-restoration.json", "replacement-om.json"} {
			if _, exists := references[name]; !exists {
				continue
			}
			body, err := os.ReadFile(filepath.Join(directories[run], name))
			if err != nil {
				return err
			}
			c[name] = retainedJSON(body)
		}
	}
	trialIDs := []string{}
	trialValues, _ := document["trials"].([]any)
	for _, value := range trialValues {
		trial := value.(map[string]any)
		run := trial["run"].(string)
		c := cases[run].(map[string]any)
		trialIDs = append(trialIDs, run)
		// These observations are already present verbatim in the canonical case.
		for trialKey, caseKey := range map[string]string{"fixture": "fixture.json", "writer-done": "writer-done.json", "outage-progress": "outage-progress.json", "application_native_cgroups": "application_native_cgroups", "sampled_resources": "sampled_resources", "kind": "kind", "objects": "objects", "payload_bytes": "payload_bytes"} {
			if value, exists := trial[trialKey]; exists {
				if previous, present := c[caseKey]; present && !reflect.DeepEqual(value, previous) {
					return fmt.Errorf("trial/case observation differs: %s/%s", run, trialKey)
				}
				c[caseKey] = value
				delete(trial, trialKey)
			}
		}
		delete(trial, "run")
		if trial["final_verification"] != nil && reflect.DeepEqual(trial["final_verification"], c["latest_readback"]) {
			delete(trial, "final_verification")
			trial["final_verification_ref"] = "latest_readback"
		}
		c["trial"] = trial
	}
	document["trials"] = trialIDs
	document["environments"] = environments
	document["configurations"] = configurations
	nativeEvidence := map[string]any{}
	for _, pattern := range []string{"results/replicas-*.json", "results/om-roles-*.json", "results/effective-bucket-*.json"} {
		paths, err := filepath.Glob(pattern)
		if err != nil {
			return err
		}
		for _, path := range paths {
			ref, err := evidenceReference(path)
			if err != nil {
				return err
			}
			var observed any
			if err := readJSON(path, &observed); err != nil {
				return err
			}
			entry := map[string]any{"raw_evidence": ref}
			if strings.HasPrefix(filepath.Base(path), "replicas-") {
				record, ok := observed.(map[string]any)
				if !ok {
					return fmt.Errorf("invalid native replica evidence %s", path)
				}
				entry["valid"] = record["valid"]
				entry["proof"] = record["proof"]
			} else {
				entry["observed"] = observed
			}
			nativeEvidence[filepath.Base(path)] = entry
		}
	}
	document["native_identity_observations"] = nativeEvidence
	document["native_identity_scope"] = "Timestamped native CLI observations; replica proof applies only to its sampled container, not every object or an independent restore. Raw source hashes preserve full replica bodies; no case association is inferred from timestamps."
	document["schema_version"] = 2
	document["schema_notes"] = "One canonical record per run in all_case_statuses; trials indexes completed trial run IDs. Trial observations reuse case fields and final_verification_ref names latest_readback. Environment observations reference deduplicated hardware/client/topology plus original header SHA256. Full native container/config data is stored once per captured configuration identity. Raw evidence references preserve complete ignored source files; absent historical identity is never inferred."
	for key := range output {
		delete(output, key)
	}
	for key, value := range document {
		output[key] = value
	}
	return nil
}

func report() error {
	return writeReport("reports/QUALIFICATION.json")
}

func writeReport(destination string) error {
	cases, err := caseDirectories()
	if err != nil {
		return err
	}
	verifiers, err := capturedVerifiers()
	if err != nil {
		return err
	}
	paths, err := filepath.Glob("results/trial-*.json")
	if err != nil {
		return err
	}
	var trials []any
	identities := map[string]executionIdentity{}
	for run := range cases {
		var id executionIdentity
		if err := readJSON("results/environment-"+run+".json", &id); err != nil && !os.IsNotExist(err) {
			return err
		}
		identities[run] = id
	}
	trialRuns := map[string]trialReport{}
	cells := map[string][]float64{}
	controls := map[string]bool{}
	controlPaths, err := filepath.Glob("results/retired/*/control-case")
	if err != nil {
		return err
	}
	controlPaths = append(controlPaths, "results/control-case")
	for _, path := range controlPaths {
		body, err := os.ReadFile(path)
		if os.IsNotExist(err) {
			continue
		}
		if err != nil {
			return err
		}
		controls[strings.TrimSpace(string(body))] = true
	}
	for _, path := range paths {
		var trial trialReport
		if err := readJSON(path, &trial); err != nil {
			return err
		}
		directory, exists := cases[trial.Run]
		if !exists {
			return fmt.Errorf("trial missing preserved source case %s", trial.Run)
		}
		var status struct{ Passed bool }
		if err := readJSON(filepath.Join(directory, "case-status.json"), &status); err != nil {
			return err
		}
		if !status.Passed {
			return fmt.Errorf("completed-trial report references failed source %s", trial.Run)
		}
		trialRuns[trial.Run] = trial
		id := identities[trial.Run]
		row := map[string]any{"run": trial.Run, "kind": trial.Kind, "objects": trial.Objects, "payload_bytes": trial.Payload, "configuration_sha256": id.Configuration, "workload_source_manifest_sha256": id.Source}
		var done struct {
			Acknowledged int
			Duration     float64 `json:"duration_s_including_gate"`
		}
		if err := readJSON(filepath.Join(directory, "writer-done.json"), &done); err != nil {
			return err
		}
		if done.Duration <= 0 {
			return fmt.Errorf("invalid writer duration")
		}
		for _, name := range []string{"fixture", "writer-done", "outage-progress"} {
			body, err := os.ReadFile(filepath.Join(directory, name+".json"))
			if os.IsNotExist(err) && (name == "outage-progress" || name == "fixture") {
				continue
			}
			if err != nil {
				return err
			}
			row[name] = retainedJSON(body)
		}
		verifications, err := filepath.Glob(filepath.Join(directory, "verify-*.json"))
		if err != nil {
			return err
		}
		if len(verifications) != 0 {
			last, err := os.ReadFile(verifications[len(verifications)-1])
			if err != nil {
				return err
			}
			row["final_verification"] = retainedJSON(last)
		}
		seconds := float64(trial.After.AtNS-trial.Before.AtNS) / 1e9
		actors := map[string]any{}
		for name, after := range trial.After.Actors {
			actors[name] = resourceDifference(trial.Before.Actors[name], after, seconds)
		}
		row["native_resources"] = actors
		captures, err := filepath.Glob(filepath.Join(directory, "cgroup-*.json"))
		if err != nil {
			return err
		}
		app := map[string]json.RawMessage{}
		for _, p := range captures {
			body, err := os.ReadFile(p)
			if err != nil {
				return err
			}
			app[filepath.Base(p)] = json.RawMessage(body)
		}
		row["application_native_cgroups"] = app
		sampled, err := sampleSummary("results/resources-" + trial.Run + ".jsonl")
		if err != nil {
			return err
		}
		row["sampled_resources"] = sampled
		trials = append(trials, row)
		if trial.Kind == "healthy" && !controls[trial.Run] {
			profile := id.key()
			if profile == "" {
				profile = "historical-identity-unavailable/" + filepath.Dir(filepath.Dir(directory))
			}
			key := fmt.Sprintf("%s/%d-objects-%d-bytes", profile, trial.Objects, trial.Payload)
			cells[key] = append(cells[key], float64(done.Acknowledged)/done.Duration)
		}
	}
	matrix := map[string]any{}
	for key, values := range cells {
		sort.Float64s(values)
		mid := len(values) / 2
		median := values[mid]
		if len(values)%2 == 0 {
			median = (values[mid-1] + values[mid]) / 2
		}
		matrix[key] = map[string]any{"repeats": len(values), "sequential_puts_per_s": map[string]float64{"median": median, "min": values[0], "max": values[len(values)-1]}}
	}
	statuses := map[string]any{}
	var qualificationCases []qualificationCase
	for name, directory := range cases {
		var status map[string]any
		statusErr := readJSON(filepath.Join(directory, "case-status.json"), &status)
		trial, hasTrial := trialRuns[name]
		kind, _ := status["kind"].(string)
		c := qualificationCase{Run: name, Kind: kind, Profile: identities[name].key(), Passed: status["passed"] == true, Complete: statusErr == nil, Control: controls[name], Trial: hasTrial, Objects: trial.Objects, Payload: trial.Payload}
		if err := statusErr; err != nil {
			status = map[string]any{"incomplete": true, "error": err.Error()}
		}
		// Include failed cases and their recovered readback, not just trials
		// that reached the normal successful end-of-case snapshot.
		for _, file := range []string{"fixture.json", "writer-done.json", "fault.json", "outage-progress.json"} {
			body, err := os.ReadFile(filepath.Join(directory, file))
			if os.IsNotExist(err) {
				continue
			}
			if err != nil {
				return err
			}
			status[file] = retainedJSON(body)
		}
		verified, err := filepath.Glob(filepath.Join(directory, "verify-*.json"))
		if err != nil {
			return err
		}
		readback := ""
		if len(verified) > 0 {
			readback = verified[len(verified)-1]
			body, err := os.ReadFile(readback)
			if err != nil {
				return err
			}
			status["latest_readback"] = retainedJSON(body)
		}
		if c.Profile != "" && c.Complete && c.Passed && c.Trial {
			proof, err := bindVerifier(verifiers[name], readback)
			if err == nil {
				status["qualification_verifier_pod"] = proof
				err = checkCaseEvidence(directory, readback, c)
			}
			if err != nil {
				c.EvidenceError = err.Error()
				status["qualification_evidence_error"] = c.EvidenceError
			}
		}
		qualificationCases = append(qualificationCases, c)
		header, err := os.ReadFile("results/environment-" + name + ".json")
		if os.IsNotExist(err) {
			status["environment"] = map[string]string{"unavailable": "Environment capture did not complete; execution identity is unknown"}
		} else if err != nil {
			return err
		} else {
			status["environment"] = json.RawMessage(header)
		}
		captures, err := filepath.Glob(filepath.Join(directory, "cgroup-*.json"))
		if err != nil {
			return err
		}
		application := map[string]json.RawMessage{}
		for _, path := range captures {
			body, err := os.ReadFile(path)
			if err != nil {
				return err
			}
			application[filepath.Base(path)] = json.RawMessage(body)
		}
		status["application_native_cgroups"] = application
		if sampled, err := sampleSummary("results/resources-" + name + ".jsonl"); err == nil {
			status["sampled_resources"] = sampled
		} else if !os.IsNotExist(err) {
			return err
		}
		statuses[name] = status
	}
	qualificationSummary := qualification(qualificationCases)
	output := map[string]any{"ozone": "2.2.2", "depth": 3, "qualified": qualificationSummary["qualified"], "qualification": qualificationSummary, "trials": trials, "matrix": matrix, "all_case_statuses": statuses, "limitations": []string{
		"Control setup is excluded from the benchmark matrix. Failed availability cases remain failed after successful data recovery; a recovery receipt is not benchmark qualification.",
		"Sequential native writer elapsed includes connection setup and source generation/journaling; no saturation or matched-competitor winner.",
		"Resource deltas span snapshots around full cases, including multipart/catch-up/verification, not just PUT timing. Individual snapshot collection is not instantaneous.",
		"Container epoch changes make deltas unavailable. Device counters remain separate to avoid summing stacked devices. Device latency/queue depth unavailable.",
		"Native source compression samples are not an Ozone codec ratio; /data includes metadata, logs, prior cases and replication overhead.",
		"Kubelet CPU/memory are interval samples and network values are native lifetime-counter ranges; raw samples remain in ignored results/resources-*.jsonl.",
		"One local VM, no independent disks/AZs, no power-loss or independent restore proof. Fresh-process reads do not establish physical cold storage.",
	}}
	if err := compactQualification(output, cases); err != nil {
		return err
	}
	body, err := json.MarshalIndent(output, "", "  ")
	if err != nil {
		return err
	}
	return os.WriteFile(destination, append(body, '\n'), 0644)
}

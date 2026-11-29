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
	"sort"
	"strconv"
	"strings"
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
		fixtures, err := filepath.Glob(filepath.Join(root, "*/fixture.json"))
		if err != nil {
			return nil, err
		}
		for _, fixture := range fixtures {
			directory := filepath.Dir(fixture)
			name := filepath.Base(directory)
			if _, exists := cases[name]; exists {
				return nil, fmt.Errorf("duplicate historical run ID %s", name)
			}
			cases[name] = directory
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
		bad := 0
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
		pass := bad == 0 && control && om && dn && repeats[1024] >= 3 && repeats[262144] >= 3
		summaries[key] = map[string]any{"qualified": pass, "runs": runs, "healthy_control": control, "om_failover": om, "datanode_loss": dn, "failed_or_incomplete_cases": bad, "matrix_repeats_by_payload_bytes": repeats}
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
			var summary any
			if err := readJSON(filepath.Join(directories[run], name), &summary); err != nil {
				return err
			}
			c[name] = summary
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
		if reflect.DeepEqual(trial["final_verification"], c["latest_readback"]) {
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
	cases, err := caseDirectories()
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
			if os.IsNotExist(err) && name == "outage-progress" {
				continue
			}
			if err != nil {
				return err
			}
			row[name] = json.RawMessage(body)
		}
		verifications, err := filepath.Glob(filepath.Join(directory, "verify-*.json"))
		if err != nil {
			return err
		}
		if len(verifications) == 0 {
			return fmt.Errorf("no exact verification for %s", trial.Run)
		}
		last, err := os.ReadFile(verifications[len(verifications)-1])
		if err != nil {
			return err
		}
		row["final_verification"] = json.RawMessage(last)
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
		qualificationCases = append(qualificationCases, qualificationCase{Run: name, Kind: kind, Profile: identities[name].key(), Passed: status["passed"] == true, Complete: statusErr == nil, Control: controls[name], Trial: hasTrial, Objects: trial.Objects, Payload: trial.Payload})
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
			status[file] = json.RawMessage(body)
		}
		verified, err := filepath.Glob(filepath.Join(directory, "verify-*.json"))
		if err != nil {
			return err
		}
		if len(verified) > 0 {
			body, err := os.ReadFile(verified[len(verified)-1])
			if err != nil {
				return err
			}
			status["latest_readback"] = json.RawMessage(body)
		}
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
	return os.WriteFile("reports/QUALIFICATION.json", append(body, '\n'), 0644)
}

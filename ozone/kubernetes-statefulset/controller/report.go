package main

import (
	"encoding/json"
	"fmt"
	"io"
	"os"
	"path/filepath"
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
		row := map[string]any{"run": trial.Run, "kind": trial.Kind, "objects": trial.Objects, "payload_bytes": trial.Payload}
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
			key := fmt.Sprintf("%d-objects-%d-bytes", trial.Objects, trial.Payload)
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
	qualified := true
	for name, directory := range cases {
		var status map[string]any
		if err := readJSON(filepath.Join(directory, "case-status.json"), &status); err != nil {
			statuses[name] = map[string]any{"incomplete": true, "error": err.Error()}
			qualified = false
		} else {
			if status["passed"] != true {
				qualified = false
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
			if err != nil {
				return err
			}
			status["environment"] = json.RawMessage(header)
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
	}
	output := map[string]any{"ozone": "2.2.2", "depth": 3, "qualified": qualified, "trials": trials, "matrix": matrix, "all_case_statuses": statuses, "limitations": []string{
		"Control setup is excluded from the benchmark matrix. Failed availability cases remain failed after successful data recovery; a recovery receipt is not benchmark qualification.",
		"Sequential native writer elapsed includes connection setup and source generation/journaling; no saturation or matched-competitor winner.",
		"Resource deltas span snapshots around full cases, including multipart/catch-up/verification, not just PUT timing. Individual snapshot collection is not instantaneous.",
		"Container epoch changes make deltas unavailable. Device counters remain separate to avoid summing stacked devices. Device latency/queue depth unavailable.",
		"Native source compression samples are not an Ozone codec ratio; /data includes metadata, logs, prior cases and replication overhead.",
		"Kubelet CPU/memory are interval samples and network values are native lifetime-counter ranges; raw samples remain in ignored results/resources-*.jsonl.",
		"One local VM, no independent disks/AZs, no power-loss or independent restore proof. Fresh-process reads do not establish physical cold storage.",
	}}
	body, err := json.MarshalIndent(output, "", "  ")
	if err != nil {
		return err
	}
	return os.WriteFile("reports/QUALIFICATION.json", append(body, '\n'), 0644)
}

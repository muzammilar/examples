package main

import (
	"bufio"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"
)

func acknowledgedDuring(path string, start, end int64) (int, error) {
	file, err := os.Open(path)
	if err != nil {
		return 0, err
	}
	defer file.Close()
	reader := bufio.NewReader(file)
	acknowledged := 0
	for {
		line, err := reader.ReadBytes('\n')
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			return 0, err
		}
		var record struct {
			Outcome string `json:"outcome"`
			AtNS    int64  `json:"at_ns"`
		}
		if err := json.Unmarshal(line, &record); err != nil {
			return 0, err
		}
		if record.Outcome == "ack" && record.AtNS >= start && record.AtNS < end {
			acknowledged++
		}
	}
	return acknowledged, nil
}

type omRole struct {
	ServerRole string `json:"serverRole"`
}

func omLeader(excluded string) (string, error) {
	deadline := time.Now().Add(2 * time.Minute)
	for time.Now().Before(deadline) {
		body, err := admin("admin", "om", "roles", "--service-id", "omservice", "--json")
		if err != nil {
			return "", err
		}
		var document []map[string]omRole
		if err := json.Unmarshal(body, &document); err != nil {
			return "", err
		}
		leader, count, members, valid := "", 0, 0, true
		for _, entry := range document {
			for name, value := range entry {
				members++
				if name != excluded && value.ServerRole == "LEADER" {
					leader, count = name, count+1
				}
				if excluded == "" && value.ServerRole != "LEADER" && value.ServerRole != "FOLLOWER" {
					valid = false
				}
			}
		}
		if count == 1 && valid && (excluded != "" || members == 3) {
			if err := save(fmt.Sprintf("results/om-roles-%d.json", time.Now().UnixNano()), json.RawMessage(body)); err != nil {
				return "", err
			}
			return leader, nil
		}
		time.Sleep(2 * time.Second)
	}
	return "", fmt.Errorf("native OM membership did not converge")
}

func touch(path string) error {
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0644)
	if err != nil {
		return err
	}
	return file.Close()
}

func scale(name string, replicas int) error {
	valid := false
	for _, r := range roles() {
		valid = valid || r.Name == name
	}
	if !valid {
		return fmt.Errorf("refuse unknown native role %q", name)
	}
	_, err := kube(nil, "scale", "statefulset/"+name, "--replicas="+strconv.Itoa(replicas))
	return err
}

func scenario(kind string, objects, payload int) (run string, resultErr error) {
	if err := owner(); err != nil {
		return "", err
	}
	if kind != "healthy" && kind != "om-failover" && kind != "datanode-loss" {
		return "", fmt.Errorf("unknown fault %q", kind)
	}
	if objects < 1 || objects > 10000 || payload < 64 || payload > 4*1024*1024 {
		return "", fmt.Errorf("invalid bounded corpus")
	}
	space, err := command(nil, "docker", "exec", cluster+"-worker", "df", "-Pk", "/var")
	if err != nil {
		return "", err
	}
	lines := strings.Split(strings.TrimSpace(string(space)), "\n")
	if len(lines) != 2 || len(strings.Fields(lines[1])) < 4 {
		return "", fmt.Errorf("invalid shared-VM disk observation")
	}
	available, err := strconv.ParseInt(strings.Fields(lines[1])[3], 10, 64)
	if err != nil {
		return "", err
	}
	// Six times source bytes budgets three data copies plus transient native work;
	// healthy MPU adds two 15 MiB objects with the same conservative allowance.
	required := int64(8*1024*1024*1024) + int64(objects)*int64(payload)*6 + 30*1024*1024*6
	if available*1024 < required {
		return "", fmt.Errorf("insufficient current disk reserve before input: %d available, %d required", available*1024, required)
	}
	var target string
	var outage *outageEvidence
	var protected *replicaProof
	if kind == "datanode-loss" {
		proof, err := protectedContainer()
		if err != nil {
			return "", err
		}
		protected = &proof
	}
	run, err = workload("init", strconv.Itoa(objects), strconv.Itoa(payload))
	if err != nil {
		return "", err
	}
	if !strings.HasPrefix(run, "run-") {
		return "", fmt.Errorf("invalid generated run ID")
	}
	if _, err := strconv.ParseUint(strings.TrimPrefix(run, "run-"), 10, 64); err != nil {
		return "", err
	}
	directory := filepath.Join("results/cases", run)
	defer func() {
		if target != "" {
			resultErr = retainFailedOutage(directory, outage, resultErr, func() error {
				return restoreFaultTarget(directory, target, outage)
			})
		}
		// Release finite actors on every failure; keep their Pods and histories for diagnosis.
		for _, name := range []string{"release-writer", "stop-reader"} {
			if _, err := os.Stat(filepath.Join(directory, name)); os.IsNotExist(err) {
				resultErr = errors.Join(resultErr, touch(filepath.Join(directory, name)))
			}
		}
		status := map[string]any{"passed": resultErr == nil, "kind": kind, "objects": objects, "payload_bytes": payload}
		if resultErr != nil {
			status["error"] = resultErr.Error()
		}
		resultErr = errors.Join(resultErr, save(filepath.Join(directory, "case-status.json"), status))
	}()
	if err := environmentHeader(run, objects, payload); err != nil {
		return run, err
	}
	before, err := observe()
	if err != nil {
		return run, err
	}
	stopSampler, err := sampleResources(run)
	if err != nil {
		return run, err
	}
	defer func() { resultErr = errors.Join(resultErr, stopSampler()) }()
	if kind == "healthy" {
		if err := touch(filepath.Join(directory, "release-writer")); err != nil {
			return run, err
		}
	}
	interval := "0"
	if kind != "healthy" {
		interval = "250"
	}
	writer, err := startWorkload("writer", run, interval)
	if err != nil {
		return run, err
	}
	if err := waitFile(filepath.Join(directory, "writer-ready.json"), writer); err != nil {
		return run, err
	}
	reader, err := startWorkload("watch", run)
	if err != nil {
		return run, err
	}
	if err := waitFile(filepath.Join(directory, "reader-ready.json"), reader); err != nil {
		return run, err
	}
	if kind == "om-failover" {
		target, err = omLeader("")
		if err != nil {
			return run, err
		}
	} else if kind == "datanode-loss" {
		target, err = chooseDataNode(run, protected)
		if err != nil {
			return run, err
		}
	}
	if target != "" {
		uid, err := currentPodUID(target + "-0")
		if err != nil {
			return run, err
		}
		outage = &outageEvidence{Target: target, OriginalPodUID: uid}
		if err := save(filepath.Join(directory, "fault.json"), map[string]any{"target": target, "original_pod_uid": uid, "mechanism": "StatefulSet scale to zero with retained PVC", "at_ns": time.Now().UnixNano(), "protected": protected}); err != nil {
			return run, err
		}
		if err := scale(target, 0); err != nil {
			return run, err
		}
		if _, err := kube(nil, "wait", "--for=delete", "pod/"+target+"-0", "--timeout=90s"); err != nil {
			return run, err
		}
		started := time.Now()
		outage.StartNS = time.Now().UnixNano()
		if err := touch(filepath.Join(directory, "release-writer")); err != nil {
			return run, err
		}
		if kind == "om-failover" {
			leader, err := omLeader(target)
			if err != nil {
				return run, err
			}
			leaderUID, err := currentPodUID(leader + "-0")
			if err != nil {
				return run, err
			}
			if leader == target || leaderUID == outage.OriginalPodUID {
				return run, fmt.Errorf("no independent replacement OM leader")
			}
			outage.ReplacementLeader = leader
			if err := save(filepath.Join(directory, "replacement-om.json"), map[string]any{"leader": leader, "pod_uid": leaderUID, "original_target": target, "original_pod_uid": outage.OriginalPodUID, "at_ns": time.Now().UnixNano()}); err != nil {
				return run, err
			}
		}
		if protected != nil {
			if _, err := waitReplicas(protected.ContainerID, protected.TargetUUID); err != nil {
				return run, err
			}
		}
		if remaining := 45*time.Second - time.Since(started); remaining > 0 {
			time.Sleep(remaining)
		}
		control, err := os.ReadFile("results/control-case")
		if err != nil {
			return run, err
		}
		if _, err := workload("verify", strings.TrimSpace(string(control))); err != nil {
			return run, err
		}
		progress, err := outage.record(directory)
		if err != nil {
			return run, err
		}
		if progress == 0 {
			return run, fmt.Errorf("no source ACK progress while the native member was absent")
		}
		if err := restoreFaultTarget(directory, target, outage); err != nil {
			return run, err
		}
		target = ""
	}
	if _, err := finishWorkload(writer); err != nil {
		return run, err
	}
	if kind == "healthy" {
		if _, err := workload("multipart", run); err != nil {
			return run, err
		}
	}
	if _, err := workload("verify", run); err != nil {
		return run, err
	}
	if _, err := omLeader(""); err != nil {
		return run, err
	}
	if protected != nil {
		if _, err := waitReplicas(protected.ContainerID, ""); err != nil {
			return run, err
		}
	}
	if err := touch(filepath.Join(directory, "stop-reader")); err != nil {
		return run, err
	}
	if _, err := finishWorkload(reader); err != nil {
		return run, err
	}
	var done struct{ Attempted, Acknowledged, Ambiguous int }
	if err := readJSON(filepath.Join(directory, "writer-done.json"), &done); err != nil {
		return run, err
	}
	if done.Attempted != objects || done.Acknowledged*100 < done.Attempted*95 || (kind == "healthy" && done.Ambiguous != 0) {
		return run, fmt.Errorf("publication contract failed: %+v", done)
	}
	after, err := observe()
	if err != nil {
		return run, err
	}
	return run, save("results/trial-"+run+".json", map[string]any{"run": run, "kind": kind, "objects": objects, "payload_bytes": payload, "before": before, "after": after})
}

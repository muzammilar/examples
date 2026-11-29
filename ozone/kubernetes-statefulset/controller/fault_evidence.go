package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"time"
)

type faultDiagnostic struct {
	Args   []string `json:"args"`
	Stdout string   `json:"stdout,omitempty"`
	Stderr string   `json:"stderr,omitempty"`
	Error  string   `json:"error,omitempty"`
}

// Fault diagnostics have an external deadline as well as the kubectl timeout.
// Missing logs remain explicit evidence; they do not override workload gates.
func boundedFaultKube(args ...string) faultDiagnostic {
	ctx, cancel := context.WithTimeout(context.Background(), 6*time.Second)
	defer cancel()
	base := []string{"--kubeconfig", filepath.Join(root, "results/kubeconfig"), "--context", "kind-" + cluster, "-n", namespace, "--request-timeout=5s"}
	cmd := exec.CommandContext(ctx, filepath.Join(root, ".build/bin/kubectl"), append(base, args...)...)
	cmd.WaitDelay = time.Second
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	err := cmd.Run()
	result := faultDiagnostic{Args: args, Stdout: stdout.String(), Stderr: stderr.String()}
	if err != nil {
		result.Error = err.Error()
	}
	return result
}

var faultEvidenceKube = boundedFaultKube

type outageEvidence struct {
	Target, OriginalPodUID, ReplacementLeader string
	StartNS                                   int64
	Recorded                                  bool
	ACKs                                      int
}

func podUID(body []byte, expectedName string) (string, error) {
	var pod struct{ Metadata struct{ Name, UID string } }
	if err := json.Unmarshal(body, &pod); err != nil {
		return "", err
	}
	if pod.Metadata.Name != expectedName || pod.Metadata.UID == "" {
		return "", fmt.Errorf("missing matching native Pod identity for %s", expectedName)
	}
	return pod.Metadata.UID, nil
}

func currentPodUID(name string) (string, error) {
	body, err := kube(nil, "get", "pod", name, "-o", "json")
	if err != nil {
		return "", err
	}
	return podUID(body, name)
}

func (outage *outageEvidence) record(directory string) (int, error) {
	if outage.Recorded {
		return outage.ACKs, nil
	}
	if outage.StartNS == 0 {
		return 0, nil
	}
	roles := faultEvidenceKube("exec", "scm1-0", "--", "env", "OZONE_HEAPSIZE_MAX=256m", "ozone", "admin", "om", "roles", "--service-id", "omservice", "--json")
	currentLeader := ""
	var members []map[string]omRole
	if roles.Error == "" && json.Unmarshal([]byte(roles.Stdout), &members) == nil {
		leader, count := "", 0
		for _, member := range members {
			for name, role := range member {
				if role.ServerRole == "LEADER" && name != outage.Target {
					leader, count = name, count+1
				}
			}
		}
		if count == 1 {
			currentLeader = leader
		}
	}
	// If role discovery itself failed, keep bounded logs from all surviving OMs.
	logLeader := currentLeader
	if logLeader == "" {
		logLeader = outage.ReplacementLeader
	}
	oms := []string{logLeader}
	if logLeader == "" {
		oms = nil
		for _, name := range []string{"om1", "om2", "om3"} {
			if name != outage.Target {
				oms = append(oms, name)
			}
		}
	}
	logs := map[string]faultDiagnostic{}
	pods := map[string]faultDiagnostic{}
	logs["gateway-0"] = faultEvidenceKube("logs", "gateway-0", "--container=ozone", "--since-time="+time.Unix(0, outage.StartNS).UTC().Format(time.RFC3339Nano), "--timestamps=true", "--tail=300", "--limit-bytes=262144")
	for _, name := range oms {
		pod := name + "-0"
		pods[pod] = faultEvidenceKube("get", "pod", pod, "-o", "json")
		logs[pod] = faultEvidenceKube("logs", pod, "--container=ozone", "--since-time="+time.Unix(0, outage.StartNS).UTC().Format(time.RFC3339Nano), "--timestamps=true", "--tail=300", "--limit-bytes=262144")
	}
	end := time.Now().UnixNano()
	count, scanErr := acknowledgedDuring(filepath.Join(directory, "writer.jsonl"), outage.StartNS, end)
	result := map[string]any{
		"outage_start_ns": outage.StartNS, "return_requested_ns": end,
		"source_acks_during_outage": count, "target": outage.Target,
		"original_pod_uid": outage.OriginalPodUID, "observed_leader": currentLeader,
		"replacement_leader_gate": outage.ReplacementLeader,
		"scope":                   "Observed before restoring the original member, including failed workload cases; log/role query errors remain diagnostics, not success evidence.",
	}
	if scanErr != nil {
		result["source_ack_scan_error"] = scanErr.Error()
	}
	writeErr := save(filepath.Join(directory, "outage-native-diagnostics.json"), map[string]any{"roles": roles, "pods": pods, "logs": logs, "at_ns": end})
	writeErr = errors.Join(writeErr, save(filepath.Join(directory, "outage-progress.json"), result))
	if writeErr == nil {
		outage.Recorded, outage.ACKs = true, count
	}
	return count, errors.Join(scanErr, writeErr)
}

func retainFailedOutage(directory string, outage *outageEvidence, primary error, restore func() error) error {
	var evidenceErr error
	if outage != nil {
		_, evidenceErr = outage.record(directory)
	}
	return errors.Join(primary, evidenceErr, restore())
}

func verifyRestoredUID(original, restored string) error {
	if original == "" || restored == "" || original == restored {
		return fmt.Errorf("no actual replacement Pod: original=%q restored=%q", original, restored)
	}
	return nil
}

func restoreFaultTarget(directory, target string, outage *outageEvidence) error {
	if err := scale(target, 1); err != nil {
		return err
	}
	if _, err := kube(nil, "rollout", "status", "statefulset/"+target, "--timeout=180s"); err != nil {
		return err
	}
	if outage == nil || outage.StartNS == 0 {
		return nil // Fault injection was never confirmed; do not invent a replacement.
	}
	uid, err := currentPodUID(target + "-0")
	if err != nil {
		return err
	}
	if err := verifyRestoredUID(outage.OriginalPodUID, uid); err != nil {
		return err
	}
	path := filepath.Join(directory, "fault-restoration.json")
	if _, err := os.Stat(path); err == nil {
		return fmt.Errorf("restoration evidence already exists: %s", path)
	} else if !os.IsNotExist(err) {
		return err
	}
	return save(path, map[string]any{"target": target, "original_pod_uid": outage.OriginalPodUID, "new_pod_uid": uid, "replacement_verified": true, "at_ns": time.Now().UnixNano()})
}

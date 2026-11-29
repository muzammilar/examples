package main

import (
	"encoding/json"
	"fmt"
	"time"
)

const recoveryPath = "results/recovery-readback.json"

var recoveryKube = kube
var recoveryVerifySources = verifySources

func requireStoppedActors() error {
	body, err := recoveryKube(nil, "get", "pods", "-l", "app=object-workload", "-o", "json")
	if err != nil {
		return err
	}
	var inventory struct {
		Items []struct {
			Metadata struct{ Name string }
			Status   struct{ Phase string }
		}
	}
	if err := json.Unmarshal(body, &inventory); err != nil {
		return err
	}
	for _, pod := range inventory.Items {
		if pod.Status.Phase != "Succeeded" && pod.Status.Phase != "Failed" {
			return fmt.Errorf("wait for finite workload %s to stop before recovery readback", pod.Metadata.Name)
		}
	}
	return nil
}

func verifyRecoveredSources(expectedProof string) (string, error) {
	if err := requireStoppedActors(); err != nil {
		return "", err
	}
	before, err := sourceProof()
	if err != nil {
		return "", err
	}
	if expectedProof != "" && before != expectedProof {
		return "", fmt.Errorf("source changed since recovery; rerun recover")
	}
	verified, err := recoveryVerifySources(true)
	if err != nil {
		return "", err
	}
	if verified != before {
		return "", fmt.Errorf("source changed during recovery readback")
	}
	if err := requireStoppedActors(); err != nil {
		return "", err
	}
	after, err := sourceProof()
	if err != nil {
		return "", err
	}
	if after != before {
		return "", fmt.Errorf("source changed during recovery readback")
	}
	return verified, nil
}

func recoverReadback() error {
	if err := owner(); err != nil {
		return err
	}
	if err := requireStoppedActors(); err != nil {
		return err
	}
	if _, err := omLeader(""); err != nil {
		return err
	}
	proof, err := verifyRecoveredSources("")
	if err != nil {
		return err
	}
	body, err := json.MarshalIndent(map[string]any{
		"source_proof": proof, "at_ns": time.Now().UnixNano(),
		"scope": "Exact post-recovery ACK and present ambiguous-body readback; original failed cases remain failed, not performance qualification",
	}, "", "  ")
	if err != nil {
		return err
	}
	// Keep every recovery observation; this pointer authorizes only the matching
	// preserved history and fresh readback during cleanup or an independent fault.
	if err := save(fmt.Sprintf("results/recovery-%d.json", time.Now().UnixNano()), json.RawMessage(body)); err != nil {
		return err
	}
	return durableFile(recoveryPath, append(body, '\n'), true)
}

func verifyForOperations() (string, error) {
	if proof, err := recoveryVerifySources(false); err == nil {
		return proof, nil
	}
	var recovery struct {
		SourceProof string `json:"source_proof"`
	}
	if err := readJSON(recoveryPath, &recovery); err != nil {
		return "", fmt.Errorf("qualification failed; run explicit recover before cleanup/independent faults: %w", err)
	}
	if !validProof(recovery.SourceProof) {
		return "", fmt.Errorf("invalid recovery source proof")
	}
	return verifyRecoveredSources(recovery.SourceProof)
}

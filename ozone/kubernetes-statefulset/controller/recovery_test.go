package main

import (
	"encoding/json"
	"errors"
	"os"
	"strings"
	"testing"
)

type recoveryFixture struct {
	phases         []string
	freshReadbacks int
	afterReadback  func() error
}

func newRecoveryFixture(t *testing.T) *recoveryFixture {
	t.Helper()
	newTeardownFixture(t)
	if err := os.WriteFile("results/cases/run-1/case-status.json", []byte("{\"passed\":false}\n"), 0644); err != nil {
		t.Fatal(err)
	}
	f := &recoveryFixture{phases: []string{"Succeeded", "Failed"}}
	oldKube, oldVerify := recoveryKube, recoveryVerifySources
	t.Cleanup(func() { recoveryKube, recoveryVerifySources = oldKube, oldVerify })
	recoveryKube = func(_ []byte, args ...string) ([]byte, error) {
		if len(args) < 2 || args[0] != "get" || args[1] != "pods" {
			return nil, errors.New("unexpected recovery external call")
		}
		var pods []map[string]any
		for _, phase := range f.phases {
			pods = append(pods, map[string]any{"metadata": map[string]string{"name": "test-actor"}, "status": map[string]string{"phase": phase}})
		}
		return json.Marshal(map[string]any{"items": pods})
	}
	recoveryVerifySources = func(allowFailed bool) (string, error) {
		if !allowFailed {
			return "", errors.New("original failed case still fails strict qualification")
		}
		f.freshReadbacks++
		proof, err := sourceProof()
		if err != nil {
			return "", err
		}
		if f.afterReadback != nil {
			if err := f.afterReadback(); err != nil {
				return "", err
			}
		}
		return proof, nil
	}
	return f
}

func recoveryReceipt(t *testing.T, proof string) {
	t.Helper()
	if err := durableRecord(recoveryPath, map[string]string{"source_proof": proof}); err != nil {
		t.Fatal(err)
	}
}

func TestRecoveryReceiptMismatchCannotAuthorizeFreshReadback(t *testing.T) {
	f := newRecoveryFixture(t)
	recoveryReceipt(t, strings.Repeat("0", 64))
	if _, err := verifyForOperations(); err == nil || !strings.Contains(err.Error(), "source changed") {
		t.Fatalf("stale receipt accepted: %v", err)
	}
	if f.freshReadbacks != 0 {
		t.Fatal("readback started under a stale receipt")
	}
}

func TestRecoveryRefusesLiveOrUnknownActors(t *testing.T) {
	for _, phase := range []string{"Running", "Pending", "Unknown", ""} {
		t.Run(phase, func(t *testing.T) {
			f := newRecoveryFixture(t)
			f.phases = []string{phase}
			proof, err := sourceProof()
			if err != nil {
				t.Fatal(err)
			}
			recoveryReceipt(t, proof)
			if _, err := verifyForOperations(); err == nil {
				t.Fatal("non-terminal actor accepted")
			}
			if f.freshReadbacks != 0 {
				t.Fatal("readback started with a live/unknown actor")
			}
		})
	}
}

func TestRecoveryRejectsHistoryChangesDuringFreshReadback(t *testing.T) {
	f := newRecoveryFixture(t)
	proof, err := sourceProof()
	if err != nil {
		t.Fatal(err)
	}
	recoveryReceipt(t, proof)
	f.afterReadback = func() error {
		return os.WriteFile("results/cases/run-1/writer.jsonl", []byte("a new acknowledged mutation\n"), 0644)
	}
	if _, err := verifyForOperations(); err == nil || !strings.Contains(err.Error(), "source changed during") {
		t.Fatalf("changed history accepted: %v", err)
	}
}

func TestRecoveryRejectsActorStartingDuringFreshReadback(t *testing.T) {
	f := newRecoveryFixture(t)
	proof, err := sourceProof()
	if err != nil {
		t.Fatal(err)
	}
	recoveryReceipt(t, proof)
	f.afterReadback = func() error { f.phases = []string{"Running"}; return nil }
	if _, err := verifyForOperations(); err == nil {
		t.Fatal("new live actor accepted after readback")
	}
}

func TestOperationalRecoveryDoesNotEraseStrictFailure(t *testing.T) {
	f := newRecoveryFixture(t)
	proof, err := sourceProof()
	if err != nil {
		t.Fatal(err)
	}
	recoveryReceipt(t, proof)
	verified, err := verifyForOperations()
	if err != nil || verified != proof {
		t.Fatalf("matching recovered input not verified: %s %v", verified, err)
	}
	if f.freshReadbacks != 1 {
		t.Fatal("operational receipt skipped fresh body verification")
	}
	if _, err := recoveryVerifySources(false); err == nil {
		t.Fatal("recovery changed strict qualification into a pass")
	}
	var status struct{ Passed bool }
	if err := readJSON("results/cases/run-1/case-status.json", &status); err != nil || status.Passed {
		t.Fatal("original failed status was changed", err)
	}
}

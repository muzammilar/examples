package main

import (
	"encoding/json"
	"os"
	"path/filepath"
	"testing"
)

func TestOutageProgressExcludesPreFaultPostReturnAndPartialTail(t *testing.T) {
	path := filepath.Join(t.TempDir(), "writer.jsonl")
	contents := "{\"outcome\":\"ack\",\"at_ns\":9}\n" +
		"{\"outcome\":\"ambiguous\",\"at_ns\":11}\n" +
		"{\"outcome\":\"ack\",\"at_ns\":12}\n" +
		"{\"outcome\":\"ack\",\"at_ns\":20}\n" +
		"{\"outcome\":\"ack\",\"at_ns\":15}"
	if err := os.WriteFile(path, []byte(contents), 0600); err != nil {
		t.Fatal(err)
	}
	count, err := acknowledgedDuring(path, 10, 20)
	if err != nil || count != 1 {
		t.Fatalf("wrong outage ACK inventory: count=%d err=%v", count, err)
	}
}

func TestReplicaAgreementRejectsFalseRecovery(t *testing.T) {
	// Native JSON field names deliberately differ from Go acronym casing.
	const body = `{"containerInfo":{"containerID":7,"state":"CLOSED"},"replicas":[
	{"datanodeDetails":{"id":{"uuid":"a"}},"state":"CLOSED","sequenceId":9,"bytesUsed":100,"keyCount":1},
	{"datanodeDetails":{"id":{"uuid":"b"}},"state":"CLOSED","sequenceId":9,"bytesUsed":100,"keyCount":1},
	{"datanodeDetails":{"id":{"uuid":"c"}},"state":"CLOSED","sequenceId":9,"bytesUsed":100,"keyCount":1}]}`
	var original containerState
	if err := json.Unmarshal([]byte(body), &original); err != nil {
		t.Fatal(err)
	}
	if original.ContainerInfo.ContainerID != 7 || original.Replicas[0].SequenceID != 9 {
		t.Fatal("native field decoding lost required evidence")
	}
	nodes := []dataNode{{ID: "a", HealthState: "HEALTHY", OpState: "IN_SERVICE"}, {ID: "b", HealthState: "HEALTHY", OpState: "IN_SERVICE"}, {ID: "c", HealthState: "HEALTHY", OpState: "IN_SERVICE"}, {ID: "d", HealthState: "HEALTHY", OpState: "IN_SERVICE"}}
	if _, ok := replicaAgreement(original, nodes, ""); !ok {
		t.Fatal("healthy three-copy proof rejected")
	}
	for _, test := range []struct {
		name   string
		mutate func(*containerState, []dataNode)
	}{
		{"duplicate replica", func(c *containerState, _ []dataNode) { c.Replicas[2].DatanodeDetails.ID.UUID = "b" }},
		{"stale sequence", func(c *containerState, _ []dataNode) { c.Replicas[1].SequenceID-- }},
		{"wrong size", func(c *containerState, _ []dataNode) { c.Replicas[1].BytesUsed-- }},
		{"wrong key count", func(c *containerState, _ []dataNode) { c.Replicas[1].KeyCount++ }},
		{"open container", func(c *containerState, _ []dataNode) { c.ContainerInfo.State = "OPEN" }},
		{"unhealthy copy", func(_ *containerState, n []dataNode) { n[0].HealthState = "DEAD" }},
		{"out of service", func(_ *containerState, n []dataNode) { n[0].OpState = "DECOMMISSIONED" }},
	} {
		t.Run(test.name, func(t *testing.T) {
			var changed containerState
			if err := json.Unmarshal([]byte(body), &changed); err != nil {
				t.Fatal(err)
			}
			copyNodes := append([]dataNode(nil), nodes...)
			test.mutate(&changed, copyNodes)
			if _, ok := replicaAgreement(changed, copyNodes, ""); ok {
				t.Fatal("false recovery accepted")
			}
		})
	}
	// A dead original plus three survivors is valid; merely omitting an original
	// from the response cannot prove it was declared DEAD by the native system.
	lost := append([]dataNode(nil), nodes...)
	lost[3].HealthState = "DEAD"
	if _, ok := replicaAgreement(original, lost, "d"); !ok {
		t.Fatal("repaired copies with native DEAD original rejected")
	}
	if _, ok := replicaAgreement(original, nodes, "d"); ok {
		t.Fatal("outage proof accepted without native DEAD member")
	}
}

func TestBoundedEnvironment(t *testing.T) {
	for _, value := range []string{"0", "10001", "128garbage", "1.5", "-1"} {
		t.Run(value, func(t *testing.T) {
			t.Setenv("TEST_OBJECTS", value)
			if _, err := boundedEnv("TEST_OBJECTS", 128, 1, 10000); err == nil {
				t.Fatal("invalid workload bound accepted")
			}
		})
	}
	t.Setenv("TEST_OBJECTS", "256")
	if value, err := boundedEnv("TEST_OBJECTS", 128, 1, 10000); err != nil || value != 256 {
		t.Fatalf("valid override: %d %v", value, err)
	}
}

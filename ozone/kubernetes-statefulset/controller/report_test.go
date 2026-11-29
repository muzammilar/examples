package main

import (
	"encoding/json"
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

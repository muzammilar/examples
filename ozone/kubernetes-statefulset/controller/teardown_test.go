package main

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"testing"
)

type teardownFixture struct {
	nodes                    map[string]cleanupNode
	volumes                  map[string]volumeIdentity
	foreignHolder            string
	namespace                string
	verifyCalls, deleteCalls int
	failNamespaceDelete      bool
	replaceNamespaceAtDelete bool
	failKindDelete           string
}

func newTeardownFixture(t *testing.T) *teardownFixture {
	t.Helper()
	t.Chdir(t.TempDir())
	oldRoot, oldCommand, oldKube, oldVerify := root, teardownCommand, teardownKube, teardownVerify
	root, _ = os.Getwd()
	t.Cleanup(func() { root, teardownCommand, teardownKube, teardownVerify = oldRoot, oldCommand, oldKube, oldVerify })
	if err := os.MkdirAll("results/cases/run-1", 0755); err != nil {
		t.Fatal(err)
	}
	for name, body := range map[string]string{"fixture.json": "{\"run\":\"run-1\"}\n", "writer.jsonl": "{\"outcome\":\"ack\"}\n", "case-status.json": "{\"passed\":true}\n"} {
		if err := os.WriteFile("results/cases/run-1/"+name, []byte(body), 0644); err != nil {
			t.Fatal(err)
		}
	}
	if err := os.WriteFile("results/control-case", []byte("run-1\n"), 0644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile("results/kubeconfig", []byte("private fixture"), 0600); err != nil {
		t.Fatal(err)
	}
	f := &teardownFixture{nodes: map[string]cleanupNode{}, volumes: map[string]volumeIdentity{"unrelated-volume": testVolume("unrelated-volume")}, namespace: "original-namespace"}
	receipt := map[string]string{}
	for i, suffix := range []string{"control-plane", "worker", "worker2", "worker3"} {
		name := cluster + "-" + suffix
		id := fmt.Sprintf("%064x", i+1)
		f.nodes[name] = cleanupNode{Name: name, ID: id, Cluster: cluster}
		f.volumes["volume-"+id] = testVolume("volume-" + id)
		receipt[name] = id
	}
	if err := save("results/cluster-owner.json", receipt); err != nil {
		t.Fatal(err)
	}
	teardownCommand = f.command
	teardownKube = f.kube
	teardownVerify = func() (string, error) {
		f.verifyCalls++
		if f.namespace == "" {
			return "", errors.New("backend already gone; verification cannot be repeated")
		}
		return sourceProof()
	}
	return f
}

func testVolume(name string) volumeIdentity {
	return volumeIdentity{Name: name, CreatedAt: "2026-11-29T00:00:00Z", Driver: "local", Mountpoint: "/var/lib/docker/volumes/" + name + "/_data", Scope: "local"}
}

func (f *teardownFixture) kube(input []byte, args ...string) ([]byte, error) {
	if len(args) > 2 && args[0] == "delete" && args[1] == "--raw" && args[2] == "/api/v1/namespaces/"+namespace {
		if f.replaceNamespaceAtDelete {
			f.namespace = "foreign-replacement-namespace"
			f.replaceNamespaceAtDelete = false
		}
		var options struct{ Preconditions struct{ UID string } }
		if err := json.Unmarshal(input, &options); err != nil {
			return nil, err
		}
		if options.Preconditions.UID == "" || options.Preconditions.UID != f.namespace {
			return nil, errors.New("namespace UID precondition failed")
		}
		var intent namespaceTeardown
		if err := readJSON(namespaceIntentPath, &intent); err != nil {
			return nil, fmt.Errorf("delete before durable intent: %w", err)
		}
		proof, err := sourceProof()
		if err != nil || intent.SourceProof != proof {
			return nil, fmt.Errorf("delete without matching source proof")
		}
		f.namespace = ""
		if f.failNamespaceDelete {
			f.failNamespaceDelete = false
			return nil, errors.New("interrupted after namespace deletion")
		}
		return nil, nil
	}
	if len(args) > 2 && args[0] == "wait" && args[1] == "--for=delete" && args[2] == "namespace/"+namespace {
		if f.namespace != "" {
			return nil, errors.New("namespace still exists")
		}
		return nil, nil
	}
	if len(args) < 3 || args[1] != "namespace" || args[2] != namespace {
		return nil, fmt.Errorf("unexpected kube call %v", args)
	}
	switch args[0] {
	case "get":
		if f.namespace == "" {
			return nil, nil
		}
		return json.Marshal(map[string]any{"metadata": map[string]string{"uid": f.namespace}})
	}
	return nil, fmt.Errorf("unexpected kube call %v", args)
}

func (f *teardownFixture) command(_ []byte, name string, args ...string) ([]byte, error) {
	if name == "kind" {
		var intent clusterTeardown
		if err := readJSON(clusterIntentPath, &intent); err != nil {
			return nil, fmt.Errorf("kind delete before durable intent: %w", err)
		}
		if len(intent.Nodes) != 4 || len(intent.Volumes) != 4 || intent.Archive == "" {
			return nil, errors.New("incomplete kind deletion intent")
		}
		f.deleteCalls++
		mode := f.failKindDelete
		f.failKindDelete = ""
		for node := range f.nodes {
			delete(f.nodes, node)
			if mode == "partial" {
				return nil, errors.New("interrupted during node deletion")
			}
		}
		if mode == "all" {
			return nil, errors.New("interrupted after all nodes were deleted")
		}
		return nil, nil
	}
	if name != "docker" || len(args) == 0 {
		return nil, fmt.Errorf("unexpected command %s %v", name, args)
	}
	switch args[0] {
	case "ps":
		for _, arg := range args {
			if strings.HasPrefix(arg, "volume=") {
				if strings.TrimPrefix(arg, "volume=") == f.foreignHolder {
					return []byte("foreign-container\n"), nil
				}
				return nil, nil
			}
		}
		names := make([]string, 0, len(f.nodes))
		for name := range f.nodes {
			names = append(names, name)
		}
		sort.Strings(names)
		var out strings.Builder
		for _, name := range names {
			n := f.nodes[name]
			fmt.Fprintf(&out, "%s\t%s\t%s\n", n.Name, n.ID, n.Cluster)
		}
		return []byte(out.String()), nil
	case "inspect":
		for _, node := range f.nodes {
			if node.ID == args[1] {
				return json.Marshal([]map[string]string{{"Type": "volume", "Name": "volume-" + node.ID}})
			}
		}
		return nil, errors.New("unknown node")
	case "volume":
		if args[1] == "inspect" {
			volume, ok := f.volumes[args[2]]
			if !ok {
				return nil, errors.New("unknown volume")
			}
			return json.Marshal([]volumeIdentity{volume})
		}
		if args[1] == "rm" {
			if args[2] == "unrelated-volume" {
				return nil, errors.New("attempted unrelated volume deletion")
			}
			delete(f.volumes, args[2])
			return nil, nil
		}
		if args[1] == "ls" {
			var names []string
			for name := range f.volumes {
				names = append(names, name)
			}
			sort.Strings(names)
			return []byte(strings.Join(names, "\n")), nil
		}
	}
	return nil, fmt.Errorf("unexpected command %s %v", name, args)
}

func TestNamespaceDeletionRetryUsesOriginalVerifiedIntent(t *testing.T) {
	f := newTeardownFixture(t)
	f.failNamespaceDelete = true
	if err := teardownNamespace(); err == nil {
		t.Fatal("expected simulated interruption")
	}
	if err := teardownNamespace(); err != nil {
		t.Fatal(err)
	}
	if f.verifyCalls != 1 {
		t.Fatalf("fabricated repeated verification after backend deletion: %d calls", f.verifyCalls)
	}
	if _, err := os.Stat("results/verified-down"); err != nil {
		t.Fatal(err)
	}
}

func TestNamespaceDeletionRetryRejectsChangedSource(t *testing.T) {
	f := newTeardownFixture(t)
	f.failNamespaceDelete = true
	if err := teardownNamespace(); err == nil {
		t.Fatal("expected simulated interruption")
	}
	if err := os.WriteFile("results/cases/run-1/writer.jsonl", []byte("changed source\n"), 0644); err != nil {
		t.Fatal(err)
	}
	if err := teardownNamespace(); err == nil {
		t.Fatal("changed source accepted")
	}
	if _, err := os.Stat("results/verified-down"); !os.IsNotExist(err) {
		t.Fatal("fabricated completion marker")
	}
}

func TestNamespaceReplacementAtDeleteCannotRemoveForeignNamespace(t *testing.T) {
	f := newTeardownFixture(t)
	f.replaceNamespaceAtDelete = true
	if err := teardownNamespace(); err == nil {
		t.Fatal("namespace replacement was deleted")
	}
	if f.namespace != "foreign-replacement-namespace" {
		t.Fatal("foreign namespace was changed")
	}
	if _, err := os.Stat("results/verified-down"); !os.IsNotExist(err) {
		t.Fatal("fabricated verified-down marker")
	}
}

func TestKindDeletionResumesAfterPartialOrCompleteNodeLoss(t *testing.T) {
	for _, mode := range []string{"partial", "all"} {
		t.Run(mode, func(t *testing.T) {
			f := newTeardownFixture(t)
			if err := teardownNamespace(); err != nil {
				t.Fatal(err)
			}
			f.failKindDelete = mode
			if err := teardownCluster(); err == nil {
				t.Fatal("expected simulated interruption")
			}
			if err := teardownCluster(); err != nil {
				t.Fatal(err)
			}
			if err := teardownCluster(); err != nil {
				t.Fatalf("completed cleanup is not idempotent: %v", err)
			}
			if len(f.nodes) != 0 || len(f.volumes) != 1 || f.volumes["unrelated-volume"].Name != "unrelated-volume" {
				t.Fatal("owned cleanup or unrelated-volume preservation failed")
			}
			var completed clusterTeardown
			if err := readJSON(lastCleanupPath, &completed); err != nil {
				t.Fatal(err)
			}
			if err := verifyTeardownSource(completed); err != nil {
				t.Fatal(err)
			}
			if _, err := os.Stat(filepath.Join(completed.Archive, "cases/run-1/writer.jsonl")); err != nil {
				t.Fatal("source evidence lost", err)
			}
		})
	}
}

func TestKindDeletionRejectsReplacedVolumesAndForeignHolders(t *testing.T) {
	for _, mode := range []string{"replacement", "holder"} {
		t.Run(mode, func(t *testing.T) {
			f := newTeardownFixture(t)
			if err := teardownNamespace(); err != nil {
				t.Fatal(err)
			}
			f.failKindDelete = "all"
			if err := teardownCluster(); err == nil {
				t.Fatal("expected interruption after node deletion")
			}
			var intent clusterTeardown
			if err := readJSON(clusterIntentPath, &intent); err != nil {
				t.Fatal(err)
			}
			name := sortedVolumeNames(intent.Volumes)[0]
			if mode == "replacement" {
				changed := f.volumes[name]
				changed.CreatedAt = "2026-11-29T01:00:00Z"
				f.volumes[name] = changed
			} else {
				f.foreignHolder = name
			}
			if err := teardownCluster(); err == nil {
				t.Fatal("unsafe volume deletion accepted")
			}
			if _, exists := f.volumes[name]; !exists {
				t.Fatal("replacement/foreign-held volume was removed")
			}
			if _, err := os.Stat("results/cases/run-1/writer.jsonl"); err != nil {
				t.Fatal("source archived despite blocked deletion", err)
			}
		})
	}
}

func TestKindDeletionRejectsUnknownOrReplacedNodesOnRetry(t *testing.T) {
	for _, mode := range []string{"unknown", "collision"} {
		t.Run(mode, func(t *testing.T) {
			f := newTeardownFixture(t)
			if err := teardownNamespace(); err != nil {
				t.Fatal(err)
			}
			f.failKindDelete = "partial"
			if err := teardownCluster(); err == nil {
				t.Fatal("expected simulated interruption")
			}
			if mode == "unknown" {
				f.nodes[cluster+"-rogue"] = cleanupNode{Name: cluster + "-rogue", ID: "rogue", Cluster: cluster}
			} else {
				name := cluster + "-worker"
				f.nodes[name] = cleanupNode{Name: name, ID: "replacement", Cluster: "unrelated"}
			}
			calls := f.deleteCalls
			if err := teardownCluster(); err == nil {
				t.Fatal("unsafe node set accepted")
			}
			if f.deleteCalls != calls {
				t.Fatal("called kind delete after finding unknown/replaced nodes")
			}
		})
	}
}

func TestArchivalResumesAtEveryMovedSourceBoundary(t *testing.T) {
	names := []string{"cases", "control-case", "cluster-owner.json", "verified-down", "teardown-intent.json"}
	for moved := 0; moved <= len(names); moved++ {
		t.Run(fmt.Sprint(moved), func(t *testing.T) {
			f := newTeardownFixture(t)
			if err := teardownNamespace(); err != nil {
				t.Fatal(err)
			}
			intent, err := prepareClusterIntent()
			if err != nil {
				t.Fatal(err)
			}
			if err := os.MkdirAll(intent.Archive, 0755); err != nil {
				t.Fatal(err)
			}
			for _, name := range names[:moved] {
				if err := os.Rename(filepath.Join("results", name), filepath.Join(intent.Archive, name)); err != nil {
					t.Fatal(err)
				}
			}
			f.nodes = map[string]cleanupNode{}
			if err := teardownCluster(); err != nil {
				t.Fatal(err)
			}
			if err := teardownCluster(); err != nil {
				t.Fatal(err)
			}
			if f.verifyCalls != 1 {
				t.Fatal("cleanup re-verified an absent backend")
			}
		})
	}
}

func TestNamespaceDeletionWithoutIntentCannotInventVerification(t *testing.T) {
	f := newTeardownFixture(t)
	f.namespace = ""
	if err := teardownNamespace(); err == nil {
		t.Fatal("absent backend accepted without prior verified intent")
	}
	if f.verifyCalls != 0 {
		t.Fatal("attempted verification without backend")
	}
}

func TestPendingTeardownBlocksStateChangesEvenAfterOwnerArchive(t *testing.T) {
	for _, intent := range []string{namespaceIntentPath, clusterIntentPath} {
		t.Run(filepath.Base(intent), func(t *testing.T) {
			newTeardownFixture(t)
			if err := os.Remove("results/cluster-owner.json"); err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(intent, []byte("{}"), 0644); err != nil {
				t.Fatal(err)
			}
			for _, action := range []string{"build", "kind-up", "up", "benchmark", "om-failover", "datanode-loss"} {
				if err := run(action); err == nil || !strings.Contains(err.Error(), "pending down/kind-down") {
					t.Fatalf("%s did not stop at the pending intent: %v", action, err)
				}
			}
			for _, action := range []string{"down", "kind-down", "status", "report"} {
				if err := guardPendingTeardown(action); err != nil {
					t.Fatal(action, err)
				}
			}
		})
	}
}

func TestSecondLifecycleReplacesLatestPointerAndPreservesFirstArchive(t *testing.T) {
	f := newTeardownFixture(t)
	if err := teardownNamespace(); err != nil {
		t.Fatal(err)
	}
	if err := teardownCluster(); err != nil {
		t.Fatal(err)
	}
	var first clusterTeardown
	if err := readJSON(lastCleanupPath, &first); err != nil {
		t.Fatal(err)
	}
	if err := guardPendingTeardown("kind-up"); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll("results/cases/run-2", 0755); err != nil {
		t.Fatal(err)
	}
	for name, body := range map[string]string{"fixture.json": "{\"run\":\"run-2\"}\n", "writer.jsonl": "second acknowledged corpus\n", "case-status.json": "{\"passed\":true}\n"} {
		if err := os.WriteFile("results/cases/run-2/"+name, []byte(body), 0644); err != nil {
			t.Fatal(err)
		}
	}
	if err := os.WriteFile("results/control-case", []byte("run-2\n"), 0644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile("results/kubeconfig", []byte("second private config"), 0600); err != nil {
		t.Fatal(err)
	}
	receipt := map[string]string{}
	for i, suffix := range []string{"control-plane", "worker", "worker2", "worker3"} {
		name, id := cluster+"-"+suffix, fmt.Sprintf("%064x", i+10)
		f.nodes[name] = cleanupNode{Name: name, ID: id, Cluster: cluster}
		f.volumes["volume-"+id] = testVolume("volume-" + id)
		receipt[name] = id
	}
	if err := save("results/cluster-owner.json", receipt); err != nil {
		t.Fatal(err)
	}
	f.namespace = "second-namespace"
	if err := teardownNamespace(); err != nil {
		t.Fatal(err)
	}
	if err := teardownCluster(); err != nil {
		t.Fatal(err)
	}
	if err := teardownCluster(); err != nil {
		t.Fatal(err)
	}
	var second clusterTeardown
	if err := readJSON(lastCleanupPath, &second); err != nil {
		t.Fatal(err)
	}
	if first.Archive == second.Archive || first.SourceProof == second.SourceProof {
		t.Fatal("latest pointer did not advance to the second verified corpus")
	}
	for _, intent := range []clusterTeardown{first, second} {
		if err := verifyTeardownSource(intent); err != nil {
			t.Fatal(err)
		}
	}
	if f.verifyCalls != 2 {
		t.Fatalf("expected one real verification per lifecycle, got %d", f.verifyCalls)
	}
}

func TestOfflineReportInitializationDoesNotRequireDocker(t *testing.T) {
	newTeardownFixture(t)
	t.Setenv("PATH", t.TempDir())
	if err := initializeAction("report"); err != nil {
		t.Fatal(err)
	}
}

func TestArchiveOwnershipRejectsForeignDirectoryBeforeDeletion(t *testing.T) {
	for _, mode := range []string{"missing-marker", "wrong-marker"} {
		t.Run(mode, func(t *testing.T) {
			f := newTeardownFixture(t)
			if err := teardownNamespace(); err != nil {
				t.Fatal(err)
			}
			intent, err := prepareClusterIntent()
			if err != nil {
				t.Fatal(err)
			}
			if err := os.RemoveAll(intent.Archive); err != nil {
				t.Fatal(err)
			}
			if err := os.Mkdir(intent.Archive, 0755); err != nil {
				t.Fatal(err)
			}
			sentinel := filepath.Join(intent.Archive, "foreign-sentinel")
			if err := os.WriteFile(sentinel, []byte("foreign directory"), 0644); err != nil {
				t.Fatal(err)
			}
			if mode == "wrong-marker" {
				wrong := intent
				wrong.SourceProof = strings.Repeat("0", 64)
				if err := durableRecord(filepath.Join(intent.Archive, "archive-owner.json"), wrong); err != nil {
					t.Fatal(err)
				}
			}
			if err := teardownCluster(); err == nil {
				t.Fatal("foreign archive adopted")
			}
			if f.deleteCalls != 0 {
				t.Fatal("deleted cluster after archive ownership failed")
			}
			if body, err := os.ReadFile(sentinel); err != nil || string(body) != "foreign directory" {
				t.Fatal("foreign archive was modified", err)
			}
		})
	}
}

func TestArchiveReservationNeverAdoptsExistingDirectory(t *testing.T) {
	newTeardownFixture(t)
	intent := clusterTeardown{Archive: "results/retired/123"}
	if err := os.MkdirAll(intent.Archive, 0755); err != nil {
		t.Fatal(err)
	}
	sentinel := filepath.Join(intent.Archive, "foreign-sentinel")
	if err := os.WriteFile(sentinel, []byte("keep"), 0644); err != nil {
		t.Fatal(err)
	}
	if err := reserveTeardownArchive(intent); err == nil {
		t.Fatal("existing directory adopted")
	}
	if body, err := os.ReadFile(sentinel); err != nil || string(body) != "keep" {
		t.Fatal("foreign directory changed", err)
	}
}

func TestCompletedEvidenceKeepsSameProofAcrossArchival(t *testing.T) {
	newTeardownFixture(t)
	beforeCompletion, err := sourceProof()
	if err != nil {
		t.Fatal(err)
	}
	for _, name := range []string{"writer-done.json", "multipart-done.json"} {
		if err := os.WriteFile("results/cases/run-1/"+name, []byte("completed evidence for "+name+"\n"), 0644); err != nil {
			t.Fatal(err)
		}
		current, err := sourceProof()
		if err != nil {
			t.Fatal(err)
		}
		if current == beforeCompletion {
			t.Fatalf("completion evidence %s is absent from source proof", name)
		}
		canonical, err := proofAt("results/cases")
		if err != nil || canonical != current {
			t.Fatalf("completion-file proof drift before archival: %s %s %v", canonical, current, err)
		}
		beforeCompletion = current
	}
	if err := teardownNamespace(); err != nil {
		t.Fatal(err)
	}
	if err := teardownCluster(); err != nil {
		t.Fatal(err)
	}
	var completed clusterTeardown
	if err := readJSON(lastCleanupPath, &completed); err != nil {
		t.Fatal(err)
	}
	archived, err := proofAt(filepath.Join(completed.Archive, "cases"))
	if err != nil || archived != beforeCompletion {
		t.Fatalf("completion-file proof drift after archival: %s %s %v", archived, beforeCompletion, err)
	}
}

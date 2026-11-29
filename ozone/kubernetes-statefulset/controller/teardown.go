package main

import (
	"bufio"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"reflect"
	"sort"
	"strconv"
	"strings"
	"time"
)

const namespaceIntentPath = "results/teardown-intent.json"
const clusterIntentPath = "results/kind-teardown.json"
const lastCleanupPath = "results/last-cleanup.json"

// Only destructive teardown calls use these seams; offline tests never invoke Docker.
var teardownCommand = command
var teardownKube = kube
var teardownVerify = verifyForOperations

func guardPendingTeardown(action string) error {
	switch action {
	case "build", "kind-up", "up", "benchmark", "om-failover", "datanode-loss", "recover":
		for _, path := range []string{namespaceIntentPath, clusterIntentPath} {
			if _, err := os.Stat(path); err == nil {
				return fmt.Errorf("finish pending down/kind-down before %s", action)
			} else if !os.IsNotExist(err) {
				return err
			}
		}
	}
	return nil
}

type namespaceTeardown struct {
	Version      int    `json:"version"`
	Cluster      string `json:"cluster"`
	NamespaceUID string `json:"namespace_uid"`
	SourceProof  string `json:"source_proof"`
}

type clusterTeardown struct {
	Version     int                       `json:"version"`
	Cluster     string                    `json:"cluster"`
	SourceProof string                    `json:"source_proof"`
	Nodes       map[string]string         `json:"nodes"`
	Volumes     map[string]volumeIdentity `json:"volumes"`
	Archive     string                    `json:"archive"`
}

// Docker volumes have no separate immutable UUID. Retain their creation identity
// and configuration rather than treating a reusable name as ownership evidence.
type volumeIdentity struct {
	Name, CreatedAt, Driver, Mountpoint, Scope string
	Labels, Options                            map[string]string
}

func inspectCleanupVolume(name string) (volumeIdentity, error) {
	var identity volumeIdentity
	body, err := teardownCommand(nil, "docker", "volume", "inspect", name)
	if err != nil {
		return identity, err
	}
	var documents []volumeIdentity
	if err := json.Unmarshal(body, &documents); err != nil {
		return identity, err
	}
	if len(documents) != 1 {
		return identity, fmt.Errorf("unexpected volume inspection for %s", name)
	}
	identity = documents[0]
	if identity.Name != name || identity.CreatedAt == "" || identity.Driver == "" || identity.Mountpoint == "" {
		return identity, fmt.Errorf("missing volume creation identity for %s", name)
	}
	return identity, nil
}

func sortedVolumeNames(volumes map[string]volumeIdentity) []string {
	names := make([]string, 0, len(volumes))
	for name := range volumes {
		names = append(names, name)
	}
	sort.Strings(names)
	return names
}

func syncDirectory(path string) error {
	directory, err := os.Open(path)
	if err != nil {
		return err
	}
	return errors.Join(directory.Sync(), directory.Close())
}

func durableFile(path string, body []byte, replace bool) error {
	file, err := os.CreateTemp(filepath.Dir(path), ".teardown-*")
	if err != nil {
		return err
	}
	defer os.Remove(file.Name())
	if _, err := file.Write(body); err != nil {
		file.Close()
		return err
	}
	if err := errors.Join(file.Sync(), file.Close()); err != nil {
		return err
	}
	if replace {
		err = os.Rename(file.Name(), path)
	} else {
		err = os.Link(file.Name(), path)
	}
	if err != nil {
		return err
	}
	return syncDirectory(filepath.Dir(path))
}

func durableRecord(path string, value any) error {
	body, err := json.MarshalIndent(value, "", "  ")
	if err != nil {
		return err
	}
	if existing, err := os.ReadFile(path); err == nil {
		var a, b any
		if json.Unmarshal(existing, &a) != nil || json.Unmarshal(body, &b) != nil || !reflect.DeepEqual(a, b) {
			return fmt.Errorf("conflicting teardown record %s", path)
		}
		return syncDirectory(filepath.Dir(path))
	} else if !os.IsNotExist(err) {
		return err
	}
	return durableFile(path, append(body, '\n'), false)
}

func validProof(proof string) bool {
	bytes, err := hex.DecodeString(proof)
	return err == nil && len(bytes) == sha256.Size
}

func namespaceUID() (string, error) {
	body, err := teardownKube(nil, "get", "namespace", namespace, "--ignore-not-found=true", "-o", "json")
	if err != nil {
		return "", err
	}
	if len(strings.TrimSpace(string(body))) == 0 {
		return "", nil
	}
	var document struct{ Metadata struct{ UID string } }
	if err := json.Unmarshal(body, &document); err != nil {
		return "", err
	}
	if document.Metadata.UID == "" {
		return "", fmt.Errorf("namespace identity missing")
	}
	return document.Metadata.UID, nil
}

func teardownNamespace() error {
	var nodes map[string]string
	if err := readJSON("results/cluster-owner.json", &nodes); err != nil {
		return err
	}
	actual, err := cleanupNodes()
	if err != nil {
		return err
	}
	if _, err := checkCleanupNodes(nodes, actual, false); err != nil {
		return err
	}
	var intent namespaceTeardown
	if err := readJSON(namespaceIntentPath, &intent); os.IsNotExist(err) {
		uid, err := namespaceUID()
		if err != nil {
			return err
		}
		if uid == "" {
			return fmt.Errorf("namespace absent without a verified teardown intent")
		}
		proof, err := teardownVerify()
		if err != nil {
			return err
		}
		intent = namespaceTeardown{Version: 1, Cluster: cluster, NamespaceUID: uid, SourceProof: proof}
		if err := durableRecord(namespaceIntentPath, intent); err != nil {
			return err
		}
	} else if err != nil {
		return err
	}
	if intent.Version != 1 || intent.Cluster != cluster || intent.NamespaceUID == "" || !validProof(intent.SourceProof) {
		return fmt.Errorf("invalid namespace teardown intent")
	}
	if err := syncDirectory("results"); err != nil {
		return err
	}
	proof, err := sourceProof()
	if err != nil {
		return err
	}
	if proof != intent.SourceProof {
		return fmt.Errorf("source changed after namespace teardown verification")
	}
	uid, err := namespaceUID()
	if err != nil {
		return err
	}
	if uid != "" && uid != intent.NamespaceUID {
		return fmt.Errorf("namespace identity changed; refuse deletion")
	}
	if uid != "" {
		body, err := json.Marshal(map[string]any{"apiVersion": "v1", "kind": "DeleteOptions", "preconditions": map[string]string{"uid": intent.NamespaceUID}})
		if err != nil {
			return err
		}
		if _, err := teardownKube(body, "delete", "--raw", "/api/v1/namespaces/"+namespace, "-f", "-"); err != nil {
			return err
		}
		if _, err := teardownKube(nil, "wait", "--for=delete", "namespace/"+namespace, "--timeout=180s"); err != nil {
			return err
		}
	}
	if uid, err := namespaceUID(); err != nil {
		return err
	} else if uid != "" {
		return fmt.Errorf("namespace still present")
	}
	marker := []byte(intent.SourceProof + "\n")
	if existing, err := os.ReadFile("results/verified-down"); err == nil {
		if string(existing) != string(marker) {
			return fmt.Errorf("conflicting namespace teardown completion")
		}
		return syncDirectory("results")
	} else if !os.IsNotExist(err) {
		return err
	}
	return durableFile("results/verified-down", marker, false)
}

type cleanupNode struct{ Name, ID, Cluster string }

func cleanupNodes() ([]cleanupNode, error) {
	body, err := teardownCommand(nil, "docker", "ps", "--all", "--no-trunc", "--format", "{{.Names}}\t{{.ID}}\t{{.Label \"io.x-k8s.kind.cluster\"}}")
	if err != nil {
		return nil, err
	}
	var nodes []cleanupNode
	scanner := bufio.NewScanner(strings.NewReader(string(body)))
	for scanner.Scan() {
		fields := strings.Split(scanner.Text(), "\t")
		if len(fields) != 3 {
			return nil, fmt.Errorf("invalid Docker node inventory")
		}
		nodes = append(nodes, cleanupNode{fields[0], fields[1], fields[2]})
	}
	return nodes, scanner.Err()
}

func checkCleanupNodes(expected map[string]string, actual []cleanupNode, requireAll bool) (int, error) {
	allowed := map[string]bool{cluster + "-control-plane": true, cluster + "-worker": true, cluster + "-worker2": true, cluster + "-worker3": true}
	if len(expected) != len(allowed) {
		return 0, fmt.Errorf("invalid owned node receipt")
	}
	for name, id := range expected {
		if !allowed[name] || id == "" {
			return 0, fmt.Errorf("invalid owned node %s", name)
		}
	}
	found := 0
	for _, node := range actual {
		id, owned := expected[node.Name]
		if node.Cluster != cluster && !owned {
			continue
		}
		if !owned || id != node.ID || node.Cluster != cluster {
			return 0, fmt.Errorf("unknown or colliding node %s; refuse cluster deletion", node.Name)
		}
		found++
	}
	if requireAll && found != len(expected) {
		return found, fmt.Errorf("owned nodes missing before cleanup intent was recorded")
	}
	return found, nil
}

func validateClusterIntent(intent clusterTeardown) error {
	if intent.Version != 1 || intent.Cluster != cluster || !validProof(intent.SourceProof) {
		return fmt.Errorf("invalid cluster teardown intent")
	}
	if filepath.Clean(intent.Archive) != intent.Archive || filepath.Dir(intent.Archive) != "results/retired" {
		return fmt.Errorf("invalid teardown archive path")
	}
	if _, err := strconv.ParseUint(filepath.Base(intent.Archive), 10, 64); err != nil {
		return fmt.Errorf("invalid teardown archive name")
	}
	if len(intent.Volumes) == 0 {
		return fmt.Errorf("no owned volume identities in teardown intent")
	}
	for name, identity := range intent.Volumes {
		if identity.Name != name || identity.CreatedAt == "" || identity.Driver == "" || identity.Mountpoint == "" {
			return fmt.Errorf("invalid owned volume identity for %s", name)
		}
	}
	_, err := checkCleanupNodes(intent.Nodes, nil, false)
	return err
}

func reserveTeardownArchive(intent clusterTeardown) error {
	if err := os.MkdirAll(filepath.Dir(intent.Archive), 0755); err != nil {
		return err
	}
	if err := os.Mkdir(intent.Archive, 0755); err != nil {
		return fmt.Errorf("reserve teardown archive: %w", err)
	}
	if err := errors.Join(syncDirectory(filepath.Dir(intent.Archive)), syncDirectory("results")); err != nil {
		return err
	}
	return durableRecord(filepath.Join(intent.Archive, "archive-owner.json"), intent)
}

func verifyArchiveOwner(intent clusterTeardown) error {
	info, err := os.Lstat(intent.Archive)
	if err != nil {
		return err
	}
	if !info.IsDir() || info.Mode()&os.ModeSymlink != 0 {
		return fmt.Errorf("teardown archive is not its reserved directory")
	}
	var owner clusterTeardown
	if err := readJSON(filepath.Join(intent.Archive, "archive-owner.json"), &owner); err != nil {
		return err
	}
	if !reflect.DeepEqual(owner, intent) {
		return fmt.Errorf("teardown archive ownership differs from its immutable intent")
	}
	return nil
}

func proofAt(cases string) (string, error) {
	paths, err := filepath.Glob(filepath.Join(cases, "*/*"))
	if err != nil {
		return "", err
	}
	sort.Strings(paths)
	hash := sha256.New()
	count := 0
	for _, path := range paths {
		name := filepath.Base(path)
		if !sourceEvidenceFile(name) {
			continue
		}
		relative, err := filepath.Rel(cases, path)
		if err != nil {
			return "", err
		}
		fmt.Fprintln(hash, filepath.Join("results/cases", relative))
		file, err := os.Open(path)
		if err != nil {
			return "", err
		}
		_, copyErr := io.Copy(hash, file)
		if err := errors.Join(copyErr, file.Close()); err != nil {
			return "", err
		}
		count++
	}
	if count == 0 {
		return "", fmt.Errorf("no source evidence in %s", cases)
	}
	return fmt.Sprintf("%x", hash.Sum(nil)), nil
}

func verifyTeardownSource(intent clusterTeardown) error {
	if err := verifyArchiveOwner(intent); err != nil {
		return err
	}
	active, archived := "results/cases", filepath.Join(intent.Archive, "cases")
	_, activeErr := os.Stat(active)
	_, archivedErr := os.Stat(archived)
	if activeErr == nil && archivedErr == nil {
		return fmt.Errorf("active and archived source both exist")
	}
	location := active
	if os.IsNotExist(activeErr) {
		location = archived
	} else if activeErr != nil {
		return activeErr
	}
	proof, err := proofAt(location)
	if err != nil {
		return err
	}
	if proof != intent.SourceProof {
		return fmt.Errorf("source history differs from verified teardown proof")
	}
	return nil
}

func prepareClusterIntent() (clusterTeardown, error) {
	var intent clusterTeardown
	var namespaceIntent namespaceTeardown
	if err := readJSON(namespaceIntentPath, &namespaceIntent); err != nil {
		return intent, err
	}
	marker, err := os.ReadFile("results/verified-down")
	if err != nil {
		return intent, err
	}
	if namespaceIntent.Version != 1 || namespaceIntent.Cluster != cluster || strings.TrimSpace(string(marker)) != namespaceIntent.SourceProof {
		return intent, fmt.Errorf("namespace teardown has not completed with this proof")
	}
	if uid, err := namespaceUID(); err != nil {
		return intent, err
	} else if uid != "" {
		return intent, fmt.Errorf("namespace must be absent before kind deletion")
	}
	if err := readJSON("results/cluster-owner.json", &intent.Nodes); err != nil {
		return intent, err
	}
	actual, err := cleanupNodes()
	if err != nil {
		return intent, err
	}
	if _, err := checkCleanupNodes(intent.Nodes, actual, true); err != nil {
		return intent, err
	}
	intent.Volumes = map[string]volumeIdentity{}
	for _, id := range intent.Nodes {
		body, err := teardownCommand(nil, "docker", "inspect", id, "--format", "{{json .Mounts}}")
		if err != nil {
			return intent, err
		}
		var mounts []struct{ Type, Name string }
		if err := json.Unmarshal(body, &mounts); err != nil {
			return intent, err
		}
		for _, mount := range mounts {
			if mount.Type == "volume" {
				if mount.Name == "" {
					return intent, fmt.Errorf("empty owned node volume identity")
				}
				identity, err := inspectCleanupVolume(mount.Name)
				if err != nil {
					return intent, err
				}
				if previous, ok := intent.Volumes[mount.Name]; ok && !reflect.DeepEqual(previous, identity) {
					return intent, fmt.Errorf("volume identity changed during capture: %s", mount.Name)
				}
				intent.Volumes[mount.Name] = identity
			}
		}
	}
	intent.Version, intent.Cluster, intent.SourceProof = 1, cluster, namespaceIntent.SourceProof
	intent.Archive = fmt.Sprintf("results/retired/%d", time.Now().UnixNano())
	if err := validateClusterIntent(intent); err != nil {
		return intent, err
	}
	if err := reserveTeardownArchive(intent); err != nil {
		return intent, err
	}
	if err := verifyTeardownSource(intent); err != nil {
		return intent, err
	}
	return intent, durableRecord(clusterIntentPath, intent)
}

func archiveTeardown(intent clusterTeardown) error {
	if err := verifyTeardownSource(intent); err != nil {
		return err
	}
	for _, name := range []string{"cases", "control-case", "cluster-owner.json", "verified-down", "teardown-intent.json"} {
		source, destination := filepath.Join("results", name), filepath.Join(intent.Archive, name)
		_, sourceErr := os.Stat(source)
		_, destinationErr := os.Stat(destination)
		if sourceErr == nil && destinationErr == nil {
			return fmt.Errorf("archive collision for %s", name)
		}
		if sourceErr == nil {
			if !os.IsNotExist(destinationErr) {
				return destinationErr
			}
			if err := os.Rename(source, destination); err != nil {
				return err
			}
			if err := errors.Join(syncDirectory("results"), syncDirectory(intent.Archive)); err != nil {
				return err
			}
		} else if !os.IsNotExist(sourceErr) {
			return sourceErr
		} else if destinationErr != nil {
			return fmt.Errorf("missing source/archive evidence %s: %w", name, destinationErr)
		}
	}
	return verifyTeardownSource(intent)
}

func teardownCluster() error {
	var intent clusterTeardown
	if err := readJSON(clusterIntentPath, &intent); os.IsNotExist(err) {
		if _, ownerErr := os.Stat("results/cluster-owner.json"); os.IsNotExist(ownerErr) {
			if err := readJSON(lastCleanupPath, &intent); err != nil {
				return err
			}
		} else if ownerErr != nil {
			return ownerErr
		} else {
			intent, err = prepareClusterIntent()
			if err != nil {
				return err
			}
		}
	} else if err != nil {
		return err
	}
	if err := validateClusterIntent(intent); err != nil {
		return err
	}
	if err := syncDirectory("results"); err != nil {
		return err
	}
	if err := verifyTeardownSource(intent); err != nil {
		return err
	}
	actual, err := cleanupNodes()
	if err != nil {
		return err
	}
	remaining, err := checkCleanupNodes(intent.Nodes, actual, false)
	if err != nil {
		return err
	}
	if remaining > 0 {
		if _, err := teardownCommand(nil, "kind", "delete", "cluster", "--name", cluster, "--kubeconfig", filepath.Join(root, "results/kubeconfig")); err != nil {
			return err
		}
	}
	actual, err = cleanupNodes()
	if err != nil {
		return err
	}
	if remaining, err := checkCleanupNodes(intent.Nodes, actual, false); err != nil {
		return err
	} else if remaining != 0 {
		return fmt.Errorf("owned nodes remain after kind deletion")
	}
	volumes, err := teardownCommand(nil, "docker", "volume", "ls", "--format", "{{.Name}}")
	if err != nil {
		return err
	}
	present := map[string]bool{}
	for _, volume := range strings.Fields(string(volumes)) {
		present[volume] = true
	}
	for _, volume := range sortedVolumeNames(intent.Volumes) {
		if present[volume] {
			identity, err := inspectCleanupVolume(volume)
			if err != nil {
				return err
			}
			if !reflect.DeepEqual(identity, intent.Volumes[volume]) {
				return fmt.Errorf("owned volume name was reused after teardown intent: %s", volume)
			}
			holders, err := teardownCommand(nil, "docker", "ps", "--all", "--filter", "volume="+volume, "--quiet")
			if err != nil {
				return err
			}
			if strings.TrimSpace(string(holders)) != "" {
				return fmt.Errorf("another container holds the receipted volume: %s", volume)
			}
			if _, err := teardownCommand(nil, "docker", "volume", "rm", volume); err != nil {
				return err
			}
		}
	}
	volumes, err = teardownCommand(nil, "docker", "volume", "ls", "--format", "{{.Name}}")
	if err != nil {
		return err
	}
	for _, volume := range strings.Fields(string(volumes)) {
		if _, owned := intent.Volumes[volume]; owned {
			return fmt.Errorf("owned node volume remains: %s", volume)
		}
	}
	if err := os.Remove("results/kubeconfig"); err != nil && !os.IsNotExist(err) {
		return err
	}
	if err := archiveTeardown(intent); err != nil {
		return err
	}
	if err := durableRecord(filepath.Join(intent.Archive, "kind-teardown.json"), intent); err != nil {
		return err
	}
	report := map[string]any{"passed": true, "cluster": cluster, "removed_node_volumes": sortedVolumeNames(intent.Volumes), "private_kubeconfig_removed": true, "archive": intent.Archive, "source_proof": intent.SourceProof}
	if err := durableRecord("results/cleanup-"+filepath.Base(intent.Archive)+".json", report); err != nil {
		return err
	}
	body, err := json.MarshalIndent(intent, "", "  ")
	if err != nil {
		return err
	}
	if err := durableFile(lastCleanupPath, append(body, '\n'), true); err != nil {
		return err
	}
	if err := os.Remove(clusterIntentPath); err != nil && !os.IsNotExist(err) {
		return err
	}
	return syncDirectory("results")
}

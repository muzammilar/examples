package main

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"time"
)

const cluster = "ozone-statefulset"
const namespace = "ozone-lab"
const workloadImage = "ozone-kubernetes-workload:local"
const nodeImage = "kindest/node:v1.37.0@sha256:a1ed56cfb0e7b93589bdf97c8cd566405a265939e3620fc4f5de89adff580ae5"

var nativeImage string

var root string

func command(input []byte, name string, args ...string) ([]byte, error) {
	ctx, cancel := context.WithTimeout(context.Background(), 12*time.Minute)
	defer cancel()
	cmd := exec.CommandContext(ctx, name, args...)
	cmd.WaitDelay = 5 * time.Second
	cmd.Stdin = bytes.NewReader(input)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	out, err := cmd.Output()
	if err != nil {
		return out, fmt.Errorf("%s %v: %w: %s", name, args, err, stderr.String())
	}
	return out, nil
}

func kube(input []byte, args ...string) ([]byte, error) {
	base := []string{"--kubeconfig", filepath.Join(root, "results/kubeconfig"), "--context", "kind-" + cluster, "-n", namespace}
	return command(input, filepath.Join(root, ".build/bin/kubectl"), append(base, args...)...)
}

func apply(value any) error {
	body, err := json.Marshal(value)
	if err != nil {
		return err
	}
	_, err = kube(body, "apply", "-f", "-")
	return err
}

func readJSON(path string, value any) error {
	body, err := os.ReadFile(path)
	if err != nil {
		return err
	}
	return json.Unmarshal(body, value)
}

func save(path string, value any) error {
	body, err := json.MarshalIndent(value, "", "  ")
	if err != nil {
		return err
	}
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0644)
	if err != nil {
		return err
	}
	defer file.Close()
	if _, err = file.Write(append(body, '\n')); err != nil {
		return err
	}
	return file.Sync()
}

func owner() error {
	var receipt map[string]string
	if err := readJSON("results/cluster-owner.json", &receipt); err != nil {
		return err
	}
	actual, err := command(nil, "kind", "get", "nodes", "--name", cluster)
	if err != nil {
		return err
	}
	if len(strings.Fields(string(actual))) != len(receipt) {
		return fmt.Errorf("owned node count changed")
	}
	for _, node := range strings.Fields(string(actual)) {
		id, err := command(nil, "docker", "inspect", "--format", "{{.Id}}", node)
		if err != nil {
			return err
		}
		if receipt[node] != strings.TrimSpace(string(id)) {
			return fmt.Errorf("node %s differs from owned receipt", node)
		}
	}
	return nil
}

func initialize() error {
	var err error
	root, err = os.Getwd()
	if err != nil {
		return err
	}
	if os.Getenv("KUBE_CONTEXT") != "kind-"+cluster || os.Getenv("KUBECONFIG") != filepath.Join(root, "results/kubeconfig") {
		return fmt.Errorf("use Make with this example's private kubeconfig/context")
	}
	endpoint, err := command(nil, "docker", "context", "inspect", "--format", `{{(index .Endpoints "docker").Host}}`)
	if err != nil {
		return err
	}
	if !strings.HasPrefix(strings.TrimSpace(string(endpoint)), "unix://") {
		return fmt.Errorf("local Unix Docker endpoint required")
	}
	os.Unsetenv("DOCKER_CONTEXT")
	os.Setenv("DOCKER_HOST", strings.TrimSpace(string(endpoint)))
	os.Setenv("KIND_EXPERIMENTAL_PROVIDER", "docker")
	arch, err := command(nil, "docker", "version", "--format", "{{.Server.Arch}}")
	if err != nil {
		return err
	}
	digests := map[string]string{
		"arm64": "sha256:3a8604975981da5babbbb3fc8f91a48392c5b8757d86e5707fdc789741a43caf",
		"amd64": "sha256:8c45148bbcf7fea99dc0e8b916cc11dce41e237a5cc9cd470a8e691de9f1130a",
	}
	digest, ok := digests[strings.TrimSpace(string(arch))]
	if !ok {
		return fmt.Errorf("unsupported Docker architecture %q", arch)
	}
	nativeImage = "docker.io/apache/ozone@" + digest
	return nil
}

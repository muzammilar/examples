package main

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"time"
)

func loadImage(image, node, arch string) error {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Minute)
	defer cancel()
	export := exec.CommandContext(ctx, "docker", "save", "--platform", "linux/"+arch, image)
	baseName := "docker.io/apache/ozone"
	if image == workloadImage {
		baseName = "docker.io/library/ozone-kubernetes-workload"
	}
	importer := exec.CommandContext(ctx, "docker", "exec", "-i", node, "ctr", "--namespace", "k8s.io", "images", "import", "--platform", "linux/"+arch, "--digests", "--base-name", baseName, "-")
	pipe, err := export.StdoutPipe()
	if err != nil {
		return err
	}
	importer.Stdin = pipe
	export.Stderr, importer.Stderr, importer.Stdout = os.Stderr, os.Stderr, os.Stdout
	if err := export.Start(); err != nil {
		return err
	}
	importErr := importer.Run()
	pipe.Close()
	exportErr := export.Wait()
	if importErr != nil {
		return fmt.Errorf("import %s into %s: %w", image, node, importErr)
	}
	if exportErr != nil {
		return exportErr
	}

	return nil
}

func kindUp() error {
	if err := prepareKubectl(); err != nil {
		return err
	}
	clusters, err := command(nil, "kind", "get", "clusters")
	if err != nil {
		return err
	}
	exists := false
	for _, name := range strings.Fields(string(clusters)) {
		exists = exists || name == cluster
	}
	if exists {
		if err := owner(); err != nil {
			return err
		}
	} else {
		if _, err := os.Stat("results/cluster-owner.json"); !os.IsNotExist(err) {
			return fmt.Errorf("missing cluster with existing ownership evidence; inspect before recreation")
		}
		if _, err := command(nil, "docker", "pull", nodeImage); err != nil {
			return err
		}
		free, err := command(nil, "docker", "run", "--rm", "--network", "none", "--entrypoint", "df", nodeImage, "-Pk", "/var")
		if err != nil {
			return err
		}
		lines := strings.Split(strings.TrimSpace(string(free)), "\n")
		if len(lines) != 2 || len(strings.Fields(lines[1])) < 4 {
			return fmt.Errorf("unexpected Docker disk observation")
		}
		available, err := strconv.ParseInt(strings.Fields(lines[1])[3], 10, 64)
		if err != nil {
			return err
		}
		if available*1024 < 20*1024*1024*1024 {
			return fmt.Errorf("at least 20 GiB free Docker disk required before creating the three-worker lab")
		}
		if err := buildWorkload(); err != nil {
			return err
		}
		var nodes []any
		nodes = append(nodes, map[string]string{"role": "control-plane"})
		for range 3 {
			nodes = append(nodes, map[string]any{"role": "worker", "extraMounts": []any{map[string]string{"hostPath": root + "/results", "containerPath": "/journal"}}})
		}
		if err := os.MkdirAll(".build", 0755); err != nil {
			return err
		}
		config, err := json.Marshal(map[string]any{"kind": "Cluster", "apiVersion": "kind.x-k8s.io/v1alpha4", "nodes": nodes})
		if err != nil {
			return err
		}
		if err := os.WriteFile(".build/kind-config.json", config, 0644); err != nil {
			return err
		}
		if _, err := command(nil, "kind", "create", "cluster", "--name", cluster, "--image", nodeImage, "--kubeconfig", root+"/results/kubeconfig", "--config", ".build/kind-config.json", "--wait", "180s"); err != nil {
			return err
		}
		names, err := command(nil, "kind", "get", "nodes", "--name", cluster)
		if err != nil {
			return err
		}
		receipt := map[string]string{}
		for _, node := range strings.Fields(string(names)) {
			id, err := command(nil, "docker", "inspect", "--format", "{{.Id}}", node)
			if err != nil {
				return err
			}
			receipt[node] = strings.TrimSpace(string(id))
		}
		if err := save("results/cluster-owner.json", receipt); err != nil {
			return err
		}
	}
	if err := buildWorkload(); err != nil {
		return err
	}
	arch, err := command(nil, "docker", "version", "--format", "{{.Server.Arch}}")
	if err != nil {
		return err
	}
	if _, err := command(nil, "docker", "pull", nativeImage); err != nil {
		return err
	}
	for _, worker := range []string{cluster + "-worker", cluster + "-worker2", cluster + "-worker3"} {
		if err := loadImage(nativeImage, worker, strings.TrimSpace(string(arch))); err != nil {
			return err
		}
	}
	return loadImage(workloadImage, cluster+"-worker", strings.TrimSpace(string(arch)))
}

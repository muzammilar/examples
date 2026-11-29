package main

import (
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"os"
	"reflect"
	"strings"
)

func verifyRuntimeEnvironment(body []byte, expected map[string]string) error {
	actual := map[string]string{}
	for _, entry := range strings.Split(string(body), "\x00") {
		if entry == "" {
			continue
		}
		key, value, ok := strings.Cut(entry, "=")
		if !ok {
			return fmt.Errorf("invalid native process environment")
		}
		if _, duplicate := actual[key]; duplicate {
			return fmt.Errorf("duplicate native environment key %s", key)
		}
		actual[key] = value
	}
	for key, value := range expected {
		observed, found := actual[key]
		if !found || observed != value {
			return fmt.Errorf("native startup environment differs for %s; configuration changes require an explicit rolling restart", key)
		}
	}
	return nil
}

func executionConfiguration() (map[string]any, error) {
	body, err := kube(nil, "get", "configmap", "ozone-config", "-o", "json")
	if err != nil {
		return nil, err
	}
	var config struct{ Data map[string]string }
	if err := json.Unmarshal(body, &config); err != nil {
		return nil, err
	}
	if len(config.Data) == 0 {
		return nil, fmt.Errorf("native configuration is empty")
	}
	body, err = kube(nil, "get", "pods", "-l", "app=ozone", "-o", "json")
	if err != nil {
		return nil, err
	}
	var inventory struct {
		Items []struct {
			Metadata struct{ Name string }
			Spec     struct {
				NodeName   string
				Containers []json.RawMessage
			}
		}
	}
	if err := json.Unmarshal(body, &inventory); err != nil {
		return nil, err
	}
	observed := map[string]struct {
		Node      string
		Container json.RawMessage
	}{}
	for _, pod := range inventory.Items {
		if len(pod.Spec.Containers) != 1 {
			return nil, fmt.Errorf("expected one native container in %s", pod.Metadata.Name)
		}
		observed[pod.Metadata.Name] = struct {
			Node      string
			Container json.RawMessage
		}{pod.Spec.NodeName, pod.Spec.Containers[0]}
	}
	if len(observed) != len(roles()) {
		return nil, fmt.Errorf("native topology differs from the declared role count")
	}
	var members []any
	for _, role := range roles() {
		pod, found := observed[role.Name+"-0"]
		if !found || pod.Node != role.Worker {
			return nil, fmt.Errorf("native role/placement mismatch for %s", role.Name)
		}
		var container struct {
			Image string
			Args  []string
			Env   []environment
		}
		if err := json.Unmarshal(pod.Container, &container); err != nil {
			return nil, err
		}
		if container.Image != nativeImage || !reflect.DeepEqual(container.Args, []string{"ozone", role.Command}) || !reflect.DeepEqual(container.Env, role.Environment) {
			return nil, fmt.Errorf("native image/command/environment drift for %s", role.Name)
		}
		// envFrom is captured at Pod creation, not updated when the ConfigMap
		// changes. Check each actual container before hashing one coherent profile.
		expectedEnvironment := make(map[string]string, len(config.Data)+len(role.Environment))
		for key, value := range config.Data {
			expectedEnvironment[key] = value
		}
		for _, variable := range role.Environment {
			expectedEnvironment[variable.Name] = variable.Value
		}
		runtimeEnvironment, err := kube(nil, "exec", role.Name+"-0", "--", "env", "-0")
		if err != nil {
			return nil, err
		}
		if err := verifyRuntimeEnvironment(runtimeEnvironment, expectedEnvironment); err != nil {
			return nil, fmt.Errorf("%s: %w", role.Name, err)
		}
		members = append(members, map[string]any{"role": role.Name, "node": pod.Node, "container": pod.Container})
	}
	effective := map[string]string{}
	for key, expected := range map[string]string{"ipc.client.connect.timeout": "1000", "ipc.client.connect.max.retries.on.timeouts": "0"} {
		value, err := kube(nil, "exec", "gateway-0", "--", "ozone", "getconf", "-confKey", key)
		if err != nil {
			return nil, err
		}
		effective[key] = strings.TrimSpace(string(value))
		if effective[key] != expected {
			return nil, fmt.Errorf("gateway effective %s=%q, expected %s", key, effective[key], expected)
		}
	}
	configuration := map[string]any{"config_map": config.Data, "members": members, "gateway_rpc_effective": effective}
	encoded, err := json.Marshal(configuration)
	if err != nil {
		return nil, err
	}
	manifest, err := workload("source")
	if err != nil {
		return nil, err
	}
	manifest = strings.TrimRight(manifest, "\n") + "\n"
	expected, err := os.ReadFile(".build/source.sha256")
	if err != nil {
		return nil, err
	}
	if manifest != string(expected) {
		return nil, fmt.Errorf("running workload source differs from the verified Docker build")
	}
	return map[string]any{
		"configuration_sha256":            fmt.Sprintf("%x", sha256.Sum256(encoded)),
		"workload_source_manifest_sha256": fmt.Sprintf("%x", sha256.Sum256([]byte(manifest))),
		"execution_configuration":         configuration,
	}, nil
}

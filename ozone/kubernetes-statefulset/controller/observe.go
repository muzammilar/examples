package main

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"strconv"
	"sync"
	"time"
)

func observe() (map[string]any, error) {
	result := map[string]any{"at_ns": time.Now().UnixNano()}
	actors := map[string]any{}
	for _, role := range roles() {
		pod := role.Name + "-0"
		state, err := kube(nil, "get", "pod", pod, "-o", "json")
		if err != nil {
			return nil, err
		}
		values := map[string]any{"pod": json.RawMessage(state)}
		for _, file := range []string{"cpu.stat", "memory.current", "memory.peak", "io.stat"} {
			body, err := kube(nil, "exec", pod, "--", "cat", "/sys/fs/cgroup/"+file)
			if err != nil {
				return nil, err
			}
			values[file] = string(body)
		}
		allocated, err := kube(nil, "exec", pod, "--", "du", "-sk", "/data")
		if err != nil {
			return nil, err
		}
		values["allocated_kib"] = string(allocated)
		epochAfter, err := kube(nil, "get", "pod", pod, "-o", "json")
		if err != nil {
			return nil, err
		}
		beforeID, beforeErr := counterEpoch(json.RawMessage(state))
		afterID, afterErr := counterEpoch(json.RawMessage(epochAfter))
		if beforeErr != nil || afterErr != nil || beforeID != afterID {
			return nil, fmt.Errorf("container epoch changed during native snapshot: %s", pod)
		}
		values["pod_after_capture"] = json.RawMessage(epochAfter)
		actors[role.Name] = values
	}
	result["actors"] = actors
	return result, nil
}

func sampleResources(run string) (func() error, error) {
	file, err := os.OpenFile("results/resources-"+run+".jsonl", os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0644)
	if err != nil {
		return nil, err
	}
	done, stopped := make(chan struct{}), make(chan struct{})
	var samplingErr error
	go func() {
		defer close(stopped)
		ticker := time.NewTicker(time.Second)
		defer ticker.Stop()
		encoder := json.NewEncoder(file)
		for {
			for _, node := range []string{cluster + "-worker", cluster + "-worker2", cluster + "-worker3"} {
				body, err := kube(nil, "get", "--request-timeout=8s", "--raw", "/api/v1/nodes/"+node+"/proxy/stats/summary")
				row := map[string]any{"at_ns": time.Now().UnixNano(), "node": node}
				if err != nil {
					row["unavailable"] = err.Error()
				} else {
					var summary struct {
						Pods []struct {
							PodRef                       struct{ Namespace string }
							Containers                   json.RawMessage
							CPU, Memory, Network, Volume json.RawMessage
						}
					}
					if err := json.Unmarshal(body, &summary); err != nil {
						row["unavailable"] = err.Error()
					} else {
						// Preserve complete native Pod records for this namespace only.
						var raw struct{ Pods []json.RawMessage }
						if err := json.Unmarshal(body, &raw); err != nil {
							samplingErr = err
							return
						}
						var selected []json.RawMessage
						for i, pod := range summary.Pods {
							if pod.PodRef.Namespace == namespace {
								selected = append(selected, raw.Pods[i])
							}
						}
						row["pods"] = selected
					}
				}
				if err := encoder.Encode(row); err != nil {
					samplingErr = err
					return
				}
			}
			select {
			case <-done:
				return
			case <-ticker.C:
			}
		}
	}()
	var once sync.Once
	return func() error {
		once.Do(func() { close(done) })
		<-stopped
		return errors.Join(samplingErr, file.Sync(), file.Close())
	}, nil
}

func environmentHeader(run string, objects, payload int) error {
	identity, err := executionConfiguration()
	if err != nil {
		return err
	}
	info, err := command(nil, "docker", "info", "--format", "{{json .}}")
	if err != nil {
		return err
	}
	var all map[string]json.RawMessage
	if err := json.Unmarshal(info, &all); err != nil {
		return err
	}
	docker := map[string]json.RawMessage{}
	for _, name := range []string{"NCPU", "MemTotal", "KernelVersion", "OperatingSystem", "ServerVersion", "Driver"} {
		docker[name] = all[name]
	}
	nodes, err := kube(nil, "get", "nodes", "-o", "json")
	if err != nil {
		return err
	}
	tunables, err := command(nil, "docker", "exec", cluster+"-worker", "sh", "-ec", "cat /proc/sys/fs/aio-max-nr /proc/sys/fs/file-max; uname -r; df -Pk /var")
	if err != nil {
		return err
	}
	header := map[string]any{
		"docker_vm": docker, "nodes": json.RawMessage(nodes), "tunables_in_order_aio_filemax_kernel_df": string(tunables),
		"native_image": nativeImage, "objects": objects, "payload_bytes": payload, "seed": 20261128,
		"topology": "three owned workers, one physical local Docker VM/default rack", "cotenancy": "only this lab's native roles, workload, live reader, admin CLI and observer; earlier cases retained",
		"client_contract": "object_store 0.14.2, no retries, connect 5s/request 10s/PUT outer 15s, one writer in flight; source manifest in .build/source.sha256",
		"disk_class":      "Docker Desktop virtual ext4 disk; physical device isolation unavailable", "at_ns": time.Now().UnixNano(),
	}
	for key, value := range identity {
		header[key] = value
	}
	return save("results/environment-"+run+".json", header)
}

func boundedEnv(name string, fallback, low, high int) (int, error) {
	text := os.Getenv(name)
	if text == "" {
		return fallback, nil
	}
	var value int
	// Parse the complete value; reject trailing garbage and out-of-bounds input.
	parsed, err := strconv.Atoi(text)
	value = parsed
	if err != nil || value < low || value > high {
		return 0, fmt.Errorf("%s must be %d..%d", name, low, high)
	}
	return value, nil
}

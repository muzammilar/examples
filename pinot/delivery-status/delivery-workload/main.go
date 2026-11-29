package main

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"
)

func run() error {
	if len(os.Args) < 2 {
		return fmt.Errorf("use init, health, setup, produce, watch, verify, topology")
	}
	if os.Args[1] == "source" {
		b, err := os.ReadFile("/source.sha256")
		if err != nil {
			return err
		}
		fmt.Print(string(b))
		return nil
	}
	if os.Args[1] == "init" {
		if len(os.Args) != 3 {
			return fmt.Errorf("init requires rows")
		}
		rows, err := strconv.Atoi(os.Args[2])
		if err != nil || rows < 1 || rows > 1000000 {
			return fmt.Errorf("rows must be 1..1000000")
		}
		id := strconv.FormatInt(time.Now().UnixNano(), 10)
		f := Fixture{id, rows, "deliveries_" + id, "deliveries-" + id, time.Now().UnixMilli()}
		if err = os.MkdirAll(f.directory(), 0755); err != nil {
			return err
		}
		if err = save(filepath.Join(f.directory(), "fixture.json"), f); err != nil {
			return err
		}
		fmt.Println(id)
		return nil
	}
	if os.Args[1] == "health" {
		for _, endpoint := range []string{"http://controller:9000/health", "http://broker:8099/health"} {
			if _, err := request("GET", endpoint, nil); err != nil {
				return err
			}
		}
		data, err := request("GET", "http://controller:9000/instances", nil)
		if err != nil {
			return err
		}
		var inventory struct {
			Instances []string `json:"instances"`
		}
		if err = json.Unmarshal(data, &inventory); err != nil {
			return err
		}
		servers := 0
		for _, id := range inventory.Instances {
			if strings.HasPrefix(id, "Server_") {
				servers++
			}
		}
		if servers != 3 {
			return fmt.Errorf("expected 3 registered Pinot servers, got %d", servers)
		}
		return nil
	}
	if len(os.Args) != 3 {
		return fmt.Errorf("run ID required")
	}
	f, err := load(os.Args[2])
	if err != nil {
		return err
	}
	defer captureResources(f, os.Args[1])
	switch os.Args[1] {
	case "setup":
		for _, name := range []string{"schema", "table"} {
			b, err := os.ReadFile("/config/" + name + ".json")
			if err != nil {
				return err
			}
			b = []byte(strings.NewReplacer("TABLE_NAME", f.Table, "TOPIC_NAME", f.Topic).Replace(string(b)))
			endpoint := "tables"
			if name == "schema" {
				endpoint = "schemas"
			}
			reply, err := request("POST", "http://controller:9000/"+endpoint, b)
			if err != nil {
				return err
			}
			if err = save(filepath.Join(f.directory(), "effective-"+name+"-request.json"), json.RawMessage(b)); err != nil {
				return err
			}
			if err = save(filepath.Join(f.directory(), name+"-response.json"), json.RawMessage(reply)); err != nil {
				return err
			}
		}
		return nil
	case "benchmark":
		return benchmark(f)
	case "produce":
		return produce(f)
	case "watch":
		return watch(f)
	case "verify":
		return verify(f)
	case "topology":
		for _, path := range []string{"externalview", "idealstate", "instances", "config"} {
			endpoint := "http://controller:9000/tables/" + f.Table + "/" + path
			if path == "config" {
				endpoint = "http://controller:9000/tables/" + f.Table + "?type=REALTIME"
			}
			if path == "instances" {
				endpoint = "http://controller:9000/instances"
			}
			b, err := request("GET", endpoint, nil)
			if err != nil {
				return err
			}
			if err = save(filepath.Join(f.directory(), fmt.Sprintf("%s-%d.json", path, time.Now().UnixNano())), json.RawMessage(b)); err != nil {
				return err
			}
		}
		return nil
	default:
		return fmt.Errorf("unknown mode")
	}
}
func main() {
	if err := run(); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func captureResources(f Fixture, role string) {
	counters := map[string]any{}
	for _, name := range []string{"cpu.stat", "memory.peak", "memory.events", "io.stat"} {
		data, err := os.ReadFile("/sys/fs/cgroup/" + name)
		if err != nil {
			counters[name] = map[string]string{"unavailable": err.Error()}
		} else {
			counters[name] = string(data)
		}
	}
	if err := save(filepath.Join(f.directory(), fmt.Sprintf("cgroup-%s-%d.json", role, time.Now().UnixNano())), counters); err != nil {
		fmt.Fprintln(os.Stderr, "resource capture:", err)
	}
}

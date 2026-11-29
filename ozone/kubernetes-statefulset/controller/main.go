package main

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"time"
)

func provision() error {
	if err := deploy(); err != nil {
		return err
	}
	if _, err := executionConfiguration(); err != nil {
		return err
	}
	if _, err := omLeader(""); err != nil {
		return err
	}
	body, err := admin("admin", "datanode", "list", "--json")
	if err != nil {
		return err
	}
	var nodes []dataNode
	if err := json.Unmarshal(body, &nodes); err != nil {
		return err
	}
	if len(nodes) != 4 {
		return fmt.Errorf("expected four DataNodes")
	}
	for _, node := range nodes {
		if node.HealthState != "HEALTHY" || node.OpState != "IN_SERVICE" {
			return fmt.Errorf("DataNode is not healthy: %+v", node)
		}
	}
	if _, err := admin("sh", "volume", "list"); err != nil {
		return err
	}
	buckets, err := admin("sh", "bucket", "list", "/s3v")
	if err != nil {
		return err
	}
	var inventory []struct{ Name string }
	if err := json.Unmarshal(buckets, &inventory); err != nil {
		return err
	}
	exists := false
	for _, bucket := range inventory {
		exists = exists || bucket.Name == "ozone-lab"
	}
	if !exists {
		if _, err := admin("sh", "bucket", "create", "--layout", "obs", "--type", "RATIS", "--replication", "THREE", "/s3v/ozone-lab"); err != nil {
			return err
		}
	}
	bucket, err := admin("sh", "bucket", "info", "/s3v/ozone-lab")
	if err != nil {
		return err
	}
	var effective struct {
		BucketLayout      string
		ReplicationConfig struct{ ReplicationType, ReplicationFactor string }
	}
	if err := json.Unmarshal(bucket, &effective); err != nil {
		return err
	}
	if effective.BucketLayout != "OBJECT_STORE" || effective.ReplicationConfig.ReplicationType != "RATIS" || effective.ReplicationConfig.ReplicationFactor != "THREE" {
		return fmt.Errorf("bucket differs from declared OBJECT_STORE/RATIS/THREE")
	}
	if err := save(fmt.Sprintf("results/effective-bucket-%d.json", time.Now().UnixNano()), json.RawMessage(bucket)); err != nil {
		return err
	}
	if _, err := os.Stat("results/control-case"); err == nil {
		_, err := verifyAll()
		return err
	} else if !os.IsNotExist(err) {
		return err
	}
	fixtures, err := filepath.Glob("results/cases/*/fixture.json")
	if err != nil {
		return err
	}
	if len(fixtures) != 0 {
		return fmt.Errorf("unreceipted control corpus exists; inspect rather than reseed")
	}
	run, err := scenario("healthy", 16, 1024)
	if err != nil {
		return err
	}
	return os.WriteFile("results/control-case", []byte(run+"\n"), 0644)
}

func run(action string) error {
	if err := guardPendingTeardown(action); err != nil {
		return err
	}
	switch action {
	case "report":
		return report()
	case "build":
		return buildWorkload()
	case "kind-up":
		return kindUp()
	case "up":
		return provision()
	case "status":
		if err := owner(); err != nil {
			return err
		}
		body, err := kube(nil, "get", "pods,pvc", "-o", "wide")
		fmt.Print(string(body))
		return err
	case "test":
		proof, err := verifyAll()
		if err == nil {
			fmt.Println(proof)
		}
		return err
	case "recover":
		return recoverReadback()
	case "down":
		return teardownNamespace()
	case "kind-down":
		return teardownCluster()
	case "om-failover", "datanode-loss":
		if _, err := verifyForOperations(); err != nil {
			return err
		}
		objects, err := boundedEnv("FAULT_OBJECTS", 256, 256, 10000)
		if err != nil {
			return err
		}
		_, err = scenario(action, objects, 262144)
		return err
	case "benchmark":
		if _, err := verifyAll(); err != nil {
			return err
		}
		repeats, err := boundedEnv("REPEATS", 3, 1, 3)
		if err != nil {
			return err
		}
		objects, err := boundedEnv("OBJECTS", 128, 1, 10000)
		if err != nil {
			return err
		}
		for range repeats {
			for _, payload := range []int{1024, 262144} {
				if _, err := scenario("healthy", objects, payload); err != nil {
					return err
				}
			}
		}
		return nil
	default:
		return fmt.Errorf("unknown lifecycle action %q", action)
	}
}

func initializeAction(action string) error {
	if action != "report" {
		return initialize()
	}
	var err error
	root, err = os.Getwd()
	return err
}

func main() {
	if len(os.Args) != 2 {
		fmt.Fprintln(os.Stderr, "use Make's lifecycle targets")
		os.Exit(2)
	}
	if err := initializeAction(os.Args[1]); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	lock := "results/controller-lock"
	if err := os.Mkdir(lock, 0755); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	err := run(os.Args[1])
	if unlockErr := os.Remove(lock); err == nil {
		err = unlockErr
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

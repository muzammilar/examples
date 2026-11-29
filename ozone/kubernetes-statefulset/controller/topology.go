package main

import (
	"encoding/json"
	"fmt"
	"os"
	"sort"
	"strconv"
	"strings"
	"time"
)

type dataNode struct {
	ID          string `json:"id"`
	HostName    string `json:"hostName"`
	HealthState string `json:"healthState"`
	OpState     string `json:"opState"`
}
type containerState struct {
	ContainerInfo struct {
		ContainerID int64
		State       string
	}
	Replicas []struct {
		DatanodeDetails                 struct{ ID struct{ UUID string } }
		State                           string
		SequenceID, BytesUsed, KeyCount int64
	}
	Pipeline struct {
		NodesInOrder []struct{ ID struct{ UUID string } }
	}
}
type replicaProof struct {
	ContainerID int64    `json:"container_id"`
	HealthyIDs  []string `json:"healthy_ids"`
	TargetUUID  string   `json:"target_uuid,omitempty"`
}

func replicaAgreement(info containerState, nodes []dataNode, excluded string) (replicaProof, bool) {
	proof := replicaProof{ContainerID: info.ContainerInfo.ContainerID}
	if info.ContainerInfo.State != "CLOSED" {
		return proof, false
	}
	alive := map[string]bool{}
	dead, healthy := excluded == "", 0
	for _, node := range nodes {
		if node.HealthState == "HEALTHY" && node.OpState == "IN_SERVICE" {
			alive[node.ID] = true
			healthy++
		}
		if node.ID == excluded && node.HealthState == "DEAD" {
			dead = true
		}
	}
	seen := map[string]bool{}
	var sequence, size, count int64
	for _, replica := range info.Replicas {
		id := replica.DatanodeDetails.ID.UUID
		if !alive[id] || replica.State != "CLOSED" {
			continue
		}
		if id == "" || seen[id] || id == excluded {
			return proof, false
		}
		if len(seen) > 0 && (replica.SequenceID != sequence || replica.BytesUsed != size || replica.KeyCount != count) {
			return proof, false
		}
		sequence, size, count = replica.SequenceID, replica.BytesUsed, replica.KeyCount
		seen[id] = true
		proof.HealthyIDs = append(proof.HealthyIDs, id)
	}
	sort.Strings(proof.HealthyIDs)
	return proof, len(seen) == 3 && dead && (excluded != "" || healthy == 4)
}

func containerInfo(id int64) (containerState, error) {
	var info containerState
	body, err := admin("admin", "container", "info", strconv.FormatInt(id, 10), "--json")
	if err != nil {
		return info, err
	}
	if err := json.Unmarshal(body, &info); err != nil {
		return info, err
	}
	return info, nil
}

func waitReplicas(id int64, excluded string) (replicaProof, error) {
	deadline := time.Now().Add(3 * time.Minute)
	for time.Now().Before(deadline) {
		info, err := containerInfo(id)
		if err != nil {
			return replicaProof{}, err
		}
		body, err := admin("admin", "datanode", "list", "--json")
		if err != nil {
			return replicaProof{}, err
		}
		var nodes []dataNode
		if err := json.Unmarshal(body, &nodes); err != nil {
			return replicaProof{}, err
		}
		proof, valid := replicaAgreement(info, nodes, excluded)
		if err := save(fmt.Sprintf("results/replicas-%d.json", time.Now().UnixNano()), map[string]any{"container": info, "nodes": nodes, "proof": proof, "valid": valid}); err != nil {
			return proof, err
		}
		if valid {
			return proof, nil
		}
		time.Sleep(3 * time.Second)
	}
	return replicaProof{}, fmt.Errorf("native three-copy agreement did not converge")
}

func keyContainer(run string) (int64, error) {
	body, err := admin("sh", "key", "info", "/s3v/ozone-lab/cases/"+run+"/object-0000000000000000")
	if err != nil {
		return 0, err
	}
	var key struct{ OzoneKeyLocations []struct{ ContainerID int64 } }
	if err := json.Unmarshal(body, &key); err != nil {
		return 0, err
	}
	if len(key.OzoneKeyLocations) != 1 || key.OzoneKeyLocations[0].ContainerID <= 0 {
		return 0, fmt.Errorf("expected one positive container ID for the small object")
	}
	return key.OzoneKeyLocations[0].ContainerID, nil
}

func protectedContainer() (replicaProof, error) {
	run, err := os.ReadFile("results/control-case")
	if err != nil {
		return replicaProof{}, err
	}
	id, err := keyContainer(strings.TrimSpace(string(run)))
	if err != nil {
		return replicaProof{}, err
	}
	info, err := containerInfo(id)
	if err != nil {
		return replicaProof{}, err
	}
	if info.ContainerInfo.State != "CLOSED" {
		if _, err := admin("admin", "container", "close", strconv.FormatInt(id, 10)); err != nil {
			return replicaProof{}, err
		}
	}
	return waitReplicas(id, "")
}

func chooseDataNode(run string, protected *replicaProof) (string, error) {
	id, err := keyContainer(run)
	if err != nil {
		return "", err
	}
	info, err := containerInfo(id)
	if err != nil {
		return "", err
	}
	body, err := admin("admin", "datanode", "list", "--json")
	if err != nil {
		return "", err
	}
	var nodes []dataNode
	if err := json.Unmarshal(body, &nodes); err != nil {
		return "", err
	}
	for _, uuid := range protected.HealthyIDs {
		for _, pipeline := range info.Pipeline.NodesInOrder {
			if pipeline.ID.UUID != uuid {
				continue
			}
			for _, node := range nodes {
				if node.ID != uuid {
					continue
				}
				for _, role := range roles() {
					if strings.HasPrefix(role.Name, "dn") && node.HostName == role.Name {
						protected.TargetUUID = uuid
						return role.Name, nil
					}
				}
			}
		}
	}
	return "", fmt.Errorf("no owned DataNode holds both protected data and the live pipeline")
}

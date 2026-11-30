package main

import (
	"encoding/json"
	"errors"
	"io"
	"os"
	"path/filepath"
	"strings"
	"unicode"
)

const (
	ownerFile    = "owner.json"
	ownerPending = ".owner.pending"
)

type resultOwner struct {
	ComposeProject string `json:"compose_project,omitempty"`
	DockerDaemonID string `json:"docker_daemon_id,omitempty"`
}

type cleanupReceipt struct {
	resultOwner
	GreptimeTablesDropped     bool   `json:"greptime_tables_dropped"`
	VictoriaSeriesDeleted     bool   `json:"victoria_series_deleted"`
	VictoriaLogsTaskCompleted string `json:"victorialogs_task_completed"`
}

func parseResultOwner(project, daemonID string) (resultOwner, error) {
	for _, value := range []string{project, daemonID} {
		if value == "" || strings.IndexFunc(value, unicode.IsSpace) >= 0 {
			return resultOwner{}, errors.New("owned workload requires a Compose project and Docker daemon ID")
		}
	}
	return resultOwner{ComposeProject: project, DockerDaemonID: daemonID}, nil
}

func readProof(path string) (map[string]json.RawMessage, error) {
	metadata, err := os.Lstat(path)
	if err != nil {
		return nil, err
	}
	const markerLimit = 64 * 1024
	if !metadata.Mode().IsRegular() || metadata.Size() > markerLimit {
		return nil, errors.New("expected a small, regular evidence marker")
	}
	file, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	defer file.Close()
	body, err := io.ReadAll(io.LimitReader(file, markerLimit+1))
	if err != nil {
		return nil, err
	}
	if len(body) > markerLimit {
		return nil, errors.New("evidence marker exceeds 64 KiB")
	}
	var fields map[string]json.RawMessage
	if err := json.Unmarshal(body, &fields); err != nil {
		return nil, err
	}
	if fields == nil {
		return nil, errors.New("evidence marker must be a JSON object")
	}
	return fields, nil
}

func proofOwner(fields map[string]json.RawMessage) (resultOwner, error) {
	project, hasProject := fields["compose_project"]
	daemonID, hasDaemonID := fields["docker_daemon_id"]
	if !hasProject && !hasDaemonID {
		return resultOwner{}, nil
	}
	var previous resultOwner
	if json.Unmarshal(project, &previous.ComposeProject) != nil || json.Unmarshal(daemonID, &previous.DockerDaemonID) != nil {
		return resultOwner{}, errors.New("evidence marker has invalid ownership fields")
	}
	return parseResultOwner(previous.ComposeProject, previous.DockerDaemonID)
}

func checkCleanupOwner(path string, next resultOwner) error {
	fields, err := readProof(path)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	proved := false
	for _, key := range []string{"workload_dropped", "workload_tables_dropped", "greptime_tables_dropped"} {
		proved = proved || string(fields[key]) == "true"
	}
	if !proved {
		return errors.New("cleanup marker does not prove workload removal")
	}
	previous, err := proofOwner(fields)
	if err != nil {
		return err
	}
	if previous != (resultOwner{}) && next != previous {
		return errors.New("cleanup marker belongs to a different Compose project or Docker daemon")
	}
	return nil
}

func checkResultsOwner(dir string, next resultOwner) (bool, error) {
	fields, err := readProof(filepath.Join(dir, ownerFile))
	if errors.Is(err, os.ErrNotExist) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	previous, err := proofOwner(fields)
	if err != nil {
		return false, err
	}
	if previous == (resultOwner{}) || previous != next {
		return false, errors.New("results belong to a different Compose project or Docker daemon")
	}
	return true, nil
}

func pendingResultsOwner(dir string) (resultOwner, bool, error) {
	fields, err := readProof(filepath.Join(dir, ownerPending))
	if errors.Is(err, os.ErrNotExist) {
		return resultOwner{}, false, nil
	}
	var truncated *json.SyntaxError
	if errors.As(err, &truncated) {
		// An incomplete stage cannot precede any workload I/O.
		return resultOwner{}, true, nil
	}
	if err != nil {
		return resultOwner{}, false, err
	}
	owner, err := proofOwner(fields)
	if err == nil && owner == (resultOwner{}) {
		err = errors.New("pending results owner is missing its identity")
	}
	return owner, true, err
}

func bindResultsOwner(dir string, owner resultOwner) error {
	stage := filepath.Join(dir, ownerPending)
	previous, pending, err := pendingResultsOwner(dir)
	if err != nil {
		return err
	}
	if pending {
		if previous != (resultOwner{}) {
			if previous != owner {
				return errors.New("pending results belong to a different Compose project or Docker daemon")
			}
			return os.Rename(stage, filepath.Join(dir, ownerFile))
		}
		if err := os.Remove(stage); err != nil {
			return err
		}
	}
	file, err := os.OpenFile(stage, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0644)
	if err != nil {
		return err
	}
	defer os.Remove(stage)
	return publishProof(file, filepath.Join(dir, ownerFile), owner)
}

// Publish the complete marker with one rename, preserving the prior receipt if
// another drop stops before recording its successful cleanup.
func writeCleanupReceipt(path string, receipt cleanupReceipt) error {
	temp, err := os.CreateTemp(filepath.Dir(path), ".cleanup-*")
	if err != nil {
		return err
	}
	defer os.Remove(temp.Name())
	if err := temp.Chmod(0644); err != nil {
		temp.Close()
		return err
	}
	return publishProof(temp, path, receipt)
}

func publishProof(file *os.File, path string, proof any) error {
	defer file.Close()
	enc := json.NewEncoder(file)
	enc.SetIndent("", "  ")
	if err := enc.Encode(proof); err != nil {
		return err
	}
	if err := file.Sync(); err != nil {
		return err
	}
	if err := file.Close(); err != nil {
		return err
	}
	return os.Rename(file.Name(), path)
}

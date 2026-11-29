package main

import (
	"bytes"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"text/template"
	"time"
)

func startWorkload(args ...string) (string, error) {
	name := fmt.Sprintf("object-%d", time.Now().UnixNano())
	t, err := template.New("workload.json").Funcs(template.FuncMap{"json": func(value any) (string, error) { body, err := json.Marshal(value); return string(body), err }}).ParseFiles("deploy/workload.json")
	if err != nil {
		return "", err
	}
	var body bytes.Buffer
	if err := t.Execute(&body, struct {
		Name string
		Args []string
		UID  int
	}{name, args, os.Getuid()}); err != nil {
		return "", err
	}
	if _, err := kube(body.Bytes(), "apply", "-f", "-"); err != nil {
		return "", err
	}
	return name, nil
}

func podPhase(name string) (string, error) {
	body, err := kube(nil, "get", "pod", name, "-o", "json")
	if err != nil {
		return "", err
	}
	var state struct {
		Status struct {
			Phase string `json:"phase"`
		} `json:"status"`
	}
	if err := json.Unmarshal(body, &state); err != nil {
		return "", err
	}
	return state.Status.Phase, nil
}

func finishWorkload(name string) (string, error) {
	deadline := time.Now().Add(4 * time.Minute)
	for time.Now().Before(deadline) {
		phase, err := podPhase(name)
		if err != nil {
			return "", err
		}
		if phase == "Succeeded" || phase == "Failed" {
			state, err := kube(nil, "get", "pod", name, "-o", "json")
			if err != nil {
				return "", err
			}
			logs, err := kube(nil, "logs", name)
			if err != nil {
				return "", err
			}
			if err := os.WriteFile("results/"+name+".json", state, 0644); err != nil {
				return "", err
			}
			if err := os.WriteFile("results/"+name+".log", logs, 0644); err != nil {
				return "", err
			}
			if phase == "Failed" {
				return "", fmt.Errorf("workload %s failed; Pod and evidence retained", name)
			}
			if _, err := kube(nil, "delete", "pod", name, "--wait=true"); err != nil {
				return "", err
			}
			return strings.TrimSpace(string(logs)), nil
		}
		time.Sleep(500 * time.Millisecond)
	}
	return "", fmt.Errorf("workload %s exceeded deadline; preserve ambiguous effects", name)
}

func workload(args ...string) (string, error) {
	name, err := startWorkload(args...)
	if err != nil {
		return "", err
	}
	return finishWorkload(name)
}

func waitFile(path, pod string) error {
	deadline := time.Now().Add(2 * time.Minute)
	for time.Now().Before(deadline) {
		if _, err := os.Stat(path); err == nil {
			return nil
		} else if !os.IsNotExist(err) {
			return err
		}
		phase, err := podPhase(pod)
		if err != nil {
			return err
		}
		if phase == "Failed" || phase == "Succeeded" {
			return fmt.Errorf("%s exited before %s", pod, path)
		}
		time.Sleep(200 * time.Millisecond)
	}
	return fmt.Errorf("missing live actor witness %s", path)
}

func admin(args ...string) ([]byte, error) {
	base := []string{"exec", "scm1-0", "--", "env", "OZONE_HEAPSIZE_MAX=256m", "ozone"}
	return kube(nil, append(base, args...)...)
}

func verifyAll() (string, error) {
	return verifySources(false)
}

// Recovery readback never changes a failed case into a passing qualification.
func verifySources(allowFailed bool) (string, error) {
	if err := owner(); err != nil {
		return "", err
	}
	fixtures, err := filepath.Glob("results/cases/*/fixture.json")
	if err != nil {
		return "", err
	}
	if len(fixtures) == 0 {
		return "", fmt.Errorf("no source corpus to verify")
	}
	for _, fixture := range fixtures {
		var status struct {
			Passed bool `json:"passed"`
		}
		if err := readJSON(filepath.Join(filepath.Dir(fixture), "case-status.json"), &status); err != nil {
			return "", err
		}
		if !status.Passed && !allowFailed {
			return "", fmt.Errorf("failed source case %s blocks qualification/teardown", fixture)
		}
		var expected struct{ Objects int }
		var done struct{ Attempted, Acknowledged, Ambiguous int }
		if err := readJSON(fixture, &expected); err != nil {
			return "", err
		}
		if err := readJSON(filepath.Join(filepath.Dir(fixture), "writer-done.json"), &done); err != nil {
			return "", err
		}
		if expected.Objects < 1 || done.Attempted != expected.Objects || done.Acknowledged+done.Ambiguous != done.Attempted {
			return "", fmt.Errorf("incomplete source publication for %s", fixture)
		}
		if _, err := workload("verify", filepath.Base(filepath.Dir(fixture))); err != nil {
			return "", err
		}
	}
	return sourceProof()
}

func sourceEvidenceFile(name string) bool {
	switch name {
	case "fixture.json", "writer.jsonl", "multipart.jsonl", "case-status.json", "writer-done.json", "multipart-done.json":
		return true
	default:
		return false
	}
}

func sourceProof() (string, error) {
	hash := sha256.New()
	paths, err := filepath.Glob("results/cases/*/*")
	if err != nil {
		return "", err
	}
	sort.Strings(paths)
	for _, path := range paths {
		name := filepath.Base(path)
		if !sourceEvidenceFile(name) {
			continue
		}
		fmt.Fprintln(hash, path)
		file, err := os.Open(path)
		if err != nil {
			return "", err
		}
		_, err = io.Copy(hash, file)
		file.Close()
		if err != nil {
			return "", err
		}
	}
	return fmt.Sprintf("%x", hash.Sum(nil)), nil
}

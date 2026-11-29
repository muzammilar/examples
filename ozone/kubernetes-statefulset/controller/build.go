package main

import (
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"io"
	"io/fs"
	"net/http"
	"os"
	"path/filepath"
	"runtime"
	"sort"
	"strings"
	"time"
)

func prepareWorkload() error {
	source, err := filepath.EvalSymlinks("object-workload")
	if err != nil {
		return err
	}
	target := ".build/object-workload"
	if err := os.RemoveAll(target); err != nil {
		return err
	}
	return filepath.WalkDir(source, func(path string, entry fs.DirEntry, walkErr error) error {
		if walkErr != nil {
			return walkErr
		}
		relative, err := filepath.Rel(source, path)
		if err != nil {
			return err
		}
		if entry.IsDir() && (entry.Name() == "target" || entry.Name() == ".git" || entry.Name() == ".build") {
			return filepath.SkipDir
		}
		destination := filepath.Join(target, relative)
		if entry.IsDir() {
			return os.MkdirAll(destination, 0755)
		}
		if !entry.Type().IsRegular() {
			return fmt.Errorf("unexpected workload entry %s", path)
		}
		if err := os.Link(path, destination); err == nil {
			return nil
		}
		input, err := os.Open(path)
		if err != nil {
			return err
		}
		defer input.Close()
		output, err := os.OpenFile(destination, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0644)
		if err != nil {
			return err
		}
		_, copyErr := io.Copy(output, input)
		closeErr := output.Close()
		if copyErr != nil {
			return copyErr
		}
		return closeErr
	})
}

func sourceManifest() (string, error) {
	paths := []string{"Cargo.toml", "Cargo.lock", "Dockerfile", ".dockerignore"}
	sources, err := filepath.Glob(".build/object-workload/src/*.rs")
	if err != nil {
		return "", err
	}
	sort.Strings(sources)
	for _, path := range sources {
		paths = append(paths, strings.TrimPrefix(path, ".build/object-workload/"))
	}
	var result strings.Builder
	for _, path := range paths {
		body, err := os.ReadFile(filepath.Join(".build/object-workload", path))
		if err != nil {
			return "", err
		}
		sum := sha256.Sum256(body)
		fmt.Fprintf(&result, "%x  %s\n", sum, path)
	}
	return result.String(), nil
}

func buildWorkload() error {
	if err := prepareWorkload(); err != nil {
		return err
	}
	expected, err := sourceManifest()
	if err != nil {
		return err
	}
	// A cached image is usable only when its embedded complete source manifest matches.
	actual, inspectErr := command(nil, "docker", "run", "--pull", "never", "--rm", "--network", "none", workloadImage, "source")
	if inspectErr != nil || string(actual) != expected {
		if _, err := command(nil, "docker", "build", "--tag", workloadImage, ".build/object-workload"); err != nil {
			return err
		}
		actual, err = command(nil, "docker", "run", "--pull", "never", "--rm", "--network", "none", workloadImage, "source")
		if err != nil {
			return err
		}
	}
	if string(actual) != expected {
		return fmt.Errorf("image source differs from materialized checkout")
	}
	return os.WriteFile(".build/source.sha256", actual, 0644)
}

func download(url string) ([]byte, error) {
	client := http.Client{Timeout: 60 * time.Second}
	response, err := client.Get(url)
	if err != nil {
		return nil, err
	}
	defer response.Body.Close()
	if response.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("%s: HTTP %d", url, response.StatusCode)
	}
	return io.ReadAll(io.LimitReader(response.Body, 128*1024*1024))
}

func prepareKubectl() error {
	url := "https://dl.k8s.io/release/v1.37.0/bin/" + runtime.GOOS + "/" + runtime.GOARCH + "/kubectl"
	checksum, err := download(url + ".sha256")
	if err != nil {
		return err
	}
	expected, err := hex.DecodeString(strings.TrimSpace(string(checksum)))
	if err != nil || len(expected) != sha256.Size {
		return fmt.Errorf("invalid upstream kubectl checksum")
	}
	path := ".build/bin/kubectl"
	body, err := os.ReadFile(path)
	if err != nil {
		body, err = download(url)
		if err != nil {
			return err
		}
	}
	actual := sha256.Sum256(body)
	if hex.EncodeToString(actual[:]) != hex.EncodeToString(expected) {
		return fmt.Errorf("kubectl checksum mismatch")
	}
	if err := os.MkdirAll(filepath.Dir(path), 0755); err != nil {
		return err
	}
	return os.WriteFile(path, body, 0755)
}

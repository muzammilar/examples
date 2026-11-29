package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"strconv"
	"strings"
	"text/template"
)

type environment struct {
	Name  string `json:"name"`
	Value string `json:"value"`
}

type role struct {
	Name, Worker, Command, Image, Memory string
	Port                                 int
	Environment                          []environment
}

func roles() []role {
	var result []role
	for _, kind := range []string{"scm", "om", "dn"} {
		count := 3
		if kind == "dn" {
			count = 4
		}
		for i := 1; i <= count; i++ {
			name := kind + strconv.Itoa(i)
			worker := cluster + "-worker"
			if i == 2 || i == 3 {
				worker += strconv.Itoa(i)
			}
			r := role{Name: name, Worker: worker, Image: nativeImage, Memory: "1Gi", Command: kind}
			switch kind {
			case "scm":
				r.Port = 9894
				r.Environment = append(r.Environment, environment{"OZONE-SITE.XML_ozone.scm.node.id", name})
				key := "ENSURE_SCM_INITIALIZED"
				if i > 1 {
					key = "ENSURE_SCM_BOOTSTRAPPED"
					r.Environment = append(r.Environment, environment{"WAITFOR", "scm" + strconv.Itoa(i-1) + ":9894"})
				}
				r.Environment = append(r.Environment, environment{key, "/data/metadata/scm/current/VERSION"})
			case "om":
				r.Port = 9862
				r.Environment = append(r.Environment, environment{"WAITFOR", "scm3:9894"}, environment{"ENSURE_OM_INITIALIZED", "/data/metadata/om/current/VERSION"}, environment{"OZONE-SITE.XML_ozone.om.node.id", name})
			case "dn":
				r.Command, r.Port, r.Memory = "datanode", 9882, "1536Mi"
				r.Environment = append(r.Environment, environment{"WAITFOR", "scm3:9894"}, environment{"OZONE_DATANODE_OPTS", "-XX:MaxDirectMemorySize=384m"}, environment{"OZONE-SITE.XML_hdds.datanode.hostname", name})
			}
			result = append(result, r)
		}
	}
	return append(result, role{Name: "gateway", Worker: cluster + "-worker", Image: nativeImage, Memory: "1Gi", Command: "s3g", Port: 8333, Environment: []environment{
		{"WAITFOR", "om1:9862"},
		// 2.2.2 otherwise retries a blackholed OM address 45 times at 20s.
		// Fail over within the unchanged 10s S3 deadline in this local lab.
		// Upstream: https://issues.apache.org/jira/browse/HDDS-17310
		{"CORE-SITE.XML_ipc.client.connect.timeout", "1000"},
		{"CORE-SITE.XML_ipc.client.connect.max.retries.on.timeouts", "0"},
	}})
}

func renderRole(r role) ([]byte, error) {
	t, err := template.New("role.json").Funcs(template.FuncMap{"json": func(value any) (string, error) { body, err := json.Marshal(value); return string(body), err }}).ParseFiles("deploy/role.json")
	if err != nil {
		return nil, err
	}
	var body bytes.Buffer
	if err := t.Execute(&body, r); err != nil {
		return nil, err
	}
	if !json.Valid(body.Bytes()) {
		return nil, fmt.Errorf("invalid rendered role %s", r.Name)
	}
	return body.Bytes(), nil
}

func service(r role) map[string]any {
	return map[string]any{"apiVersion": "v1", "kind": "Service", "metadata": map[string]any{"name": r.Name, "namespace": namespace}, "spec": map[string]any{"clusterIP": "None", "publishNotReadyAddresses": true, "selector": map[string]string{"app": "ozone", "role": r.Name}, "ports": []any{map[string]any{"name": "native", "port": r.Port}}}}
}

func deploy() error {
	if err := owner(); err != nil {
		return err
	}
	if err := apply(map[string]any{"apiVersion": "v1", "kind": "Namespace", "metadata": map[string]string{"name": namespace}}); err != nil {
		return err
	}
	body, err := os.ReadFile("deploy/ozone.env")
	if err != nil {
		return err
	}
	config := map[string]string{}
	for _, line := range strings.Split(string(body), "\n") {
		if strings.TrimSpace(line) == "" || strings.HasPrefix(line, "#") {
			continue
		}
		key, value, ok := strings.Cut(line, "=")
		if !ok {
			return fmt.Errorf("invalid native configuration line")
		}
		config[key] = value
	}
	if err := apply(map[string]any{"apiVersion": "v1", "kind": "ConfigMap", "metadata": map[string]string{"name": "ozone-config", "namespace": namespace}, "data": config}); err != nil {
		return err
	}
	// Publish every stable headless name before bootstrapping the HA members.
	for _, r := range roles() {
		if err := apply(service(r)); err != nil {
			return err
		}
	}
	if err := apply(map[string]any{"apiVersion": "v1", "kind": "Service", "metadata": map[string]string{"name": "object-store", "namespace": namespace}, "spec": map[string]any{"selector": map[string]string{"role": "gateway"}, "ports": []any{map[string]int{"port": 8333}}}}); err != nil {
		return err
	}
	for _, r := range roles() {
		body, err := renderRole(r)
		if err != nil {
			return err
		}
		if _, err := kube(body, "apply", "-f", "-"); err != nil {
			return err
		}
	}
	for _, r := range roles() {
		if _, err := kube(nil, "rollout", "status", "statefulset/"+r.Name, "--timeout=300s"); err != nil {
			return err
		}
	}
	return nil
}

package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"reflect"
	"strconv"
	"syscall"
)

func grafanaUI(ctx context.Context, path string, value any) error {
	if path != "/api/health" && path != "/api/datasources" {
		return errors.New("unsupported native Grafana API path")
	}
	request, err := http.NewRequestWithContext(ctx, "GET", "http://grafana:3000"+path, nil)
	if err != nil {
		return err
	}
	request.SetBasicAuth("admin", "Local-Grafana-only")
	response, err := httpClient.Do(request)
	if err != nil {
		return err
	}
	defer response.Body.Close()
	if response.StatusCode != 200 {
		return fmt.Errorf("Grafana API returned %d", response.StatusCode)
	}
	return json.NewDecoder(io.LimitReader(response.Body, 1<<20)).Decode(value)
}

func healthGrafana(ctx context.Context) error {
	var health map[string]any
	if err := grafanaUI(ctx, "/api/health", &health); err != nil {
		return err
	}
	if health["database"] != "ok" {
		return errors.New("Grafana metadata database unhealthy")
	}
	var sources []struct {
		UID  string `json:"uid"`
		Type string `json:"type"`
		URL  string `json:"url"`
	}
	if err := grafanaUI(ctx, "/api/datasources", &sources); err != nil {
		return err
	}
	expected := map[string]string{"incident-metrics": "prometheus|http://prometheus:9090", "incident-logs": "loki|http://loki:3100", "incident-traces": "tempo|http://tempo:3200"}
	if len(sources) != len(expected) {
		return errors.New("Grafana datasource inventory differs")
	}
	for _, source := range sources {
		if expected[source.UID] != source.Type+"|"+source.URL {
			return errors.New("unexpected Grafana datasource")
		}
	}
	for _, endpoint := range []string{"http://prometheus:9090/-/ready", "http://loki:3100/ready", "http://tempo:3200/ready", "http://grafana-collector:13133/"} {
		response, err := get(ctx, endpoint, "")
		if err != nil {
			return err
		}
		_, readErr := io.Copy(io.Discard, io.LimitReader(response.Body, 1<<20))
		err = response.Body.Close()
		if err = errors.Join(err, readErr); err != nil {
			return err
		}
	}
	return json.NewEncoder(os.Stdout).Encode(map[string]any{"grafana": health, "datasources": sources, "native_roles_ready": true})
}

func readGrafana(ctx context.Context, f Fixture, signal string) ([]int, error) {
	switch signal {
	case "metrics":
		return metricReadback(ctx, "grafana", f)
	case "logs":
		return logReadback(ctx, "grafana", f)
	case "traces":
		projected := 0
		seen, err := traceReadback(ctx, "grafana", f, false, &projected)
		if projected != 0 {
			return nil, errors.New("unexpected trace type projection")
		}
		return seen, err
	default:
		return nil, errors.New("unknown signal")
	}
}

func grafanaPoint(ctx context.Context, f Fixture, signal string, id int) (bool, error) {
	switch signal {
	case "metrics":
		series, stamp, value := f.metricValue(id)
		params := url.Values{"query": {fmt.Sprintf(`checkout_latency_microseconds{run="%s",series="%d"}[1s]`, f.Run, series)}, "time": {fmt.Sprintf("%d.%03d", (stamp+500)/1000, (stamp+500)%1000)}}
		response, err := get(ctx, metricEndpoint("grafana")+"?"+params.Encode(), "")
		if err != nil {
			return false, err
		}
		defer response.Body.Close()
		var result struct {
			Status string `json:"status"`
			Data   struct {
				Type   string `json:"resultType"`
				Result []struct {
					Metric map[string]string    `json:"metric"`
					Values [][2]json.RawMessage `json:"values"`
				} `json:"result"`
			} `json:"data"`
		}
		if err = json.NewDecoder(io.LimitReader(response.Body, 1<<20)).Decode(&result); err != nil {
			return false, err
		}
		if result.Status != "success" || result.Data.Type != "matrix" {
			return false, errors.New("invalid native metric point response")
		}
		if len(result.Data.Result) == 0 {
			return false, nil
		}
		if len(result.Data.Result) != 1 {
			return false, &wrongValue{errors.New("duplicate metric series")}
		}
		row := result.Data.Result[0]
		actual, err := checkMetricLabels(row.Metric, f)
		if err != nil {
			return false, &wrongValue{err}
		}
		if actual != series || len(row.Values) != 1 {
			return false, &wrongValue{errors.New("wrong native metric point")}
		}
		timeMS, err := timestampMS(row.Values[0][0])
		if err != nil {
			return false, err
		}
		var encoded string
		if err = json.Unmarshal(row.Values[0][1], &encoded); err != nil {
			return false, err
		}
		found, err := strconv.ParseFloat(encoded, 64)
		if err != nil {
			return false, err
		}
		if timeMS != stamp || found != value {
			return false, &wrongValue{errors.New("metric value/time differs")}
		}
		return true, nil
	case "logs":
		request := id / f.LogsPerRequest
		rows, err := logChunk(ctx, "grafana", f, request, request+1)
		if err != nil {
			return false, err
		}
		copies := 0
		for _, row := range rows {
			actual, err := checkLog(f, row, request, request+1)
			if err != nil {
				return false, &wrongValue{err}
			}
			if actual == id {
				copies++
			}
		}
		if copies > 1 {
			return false, &wrongValue{errors.New("duplicate native log")}
		}
		return copies == 1, nil
	case "traces":
		rows, err := nativeTrace(ctx, "grafana", f, id)
		if err != nil {
			return false, err
		}
		if len(rows) == 0 {
			return false, nil
		}
		if len(rows) > 3 {
			return false, &wrongValue{errors.New("duplicate native span")}
		}
		if len(rows) != 3 {
			return false, nil
		}
		seen := map[string]bool{}
		for _, row := range rows {
			matched := false
			for role := 0; role < 3; role++ {
				expected, err := expectedSpan(f, id, role)
				if err != nil {
					return false, err
				}
				if reflect.DeepEqual(row, expected) && !seen[row.SpanID] {
					matched = true
					seen[row.SpanID] = true
					break
				}
			}
			if !matched {
				return false, &wrongValue{errors.New("native trace fields or identity differ")}
			}
		}
		return true, nil
	default:
		return false, errors.New("unknown signal")
	}
}

func prepareNativeData(uid int) error {
	if uid != 472 && uid != 65534 && uid != 10001 {
		return errors.New("unsupported native data UID")
	}
	info, err := os.Stat("/data")
	if err != nil {
		return err
	}
	owner, ok := info.Sys().(*syscall.Stat_t)
	if !ok {
		return errors.New("cannot inspect native data ownership")
	}
	if owner.Uid == uint32(uid) {
		return nil
	}
	entries, err := os.ReadDir("/data")
	if err != nil {
		return err
	}
	if len(entries) != 0 {
		return errors.New("refuse to change ownership of nonempty storage")
	}
	if err = os.Chmod("/data", 0750); err != nil {
		return err
	}
	return os.Chown("/data", uid, uid)
}

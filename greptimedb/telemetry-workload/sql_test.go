package main

import (
	"encoding/json"
	"testing"
)

func TestSQLRowsPreserveNativeRegionIDs(t *testing.T) {
	rows, err := decodeSQLRows[json.RawMessage]([]byte(`{
	    "code": 0, "output": [{"records": {"rows": [
	        ["fleet_load", 9007199254740993, 4, "ALIVE"]
	    ]}}]
	}`))
	if err != nil {
		t.Fatal(err)
	}
	wire, err := json.Marshal(rows)
	if err != nil {
		t.Fatal(err)
	}
	if want := `[["fleet_load",9007199254740993,4,"ALIVE"]]`; string(wire) != want {
		t.Fatalf("SQL CLI rows = %s, want %s", wire, want)
	}
}

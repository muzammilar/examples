package main

import "testing"

func TestUpdatedConfigMapCannotRelabelStalePodEnvironment(t *testing.T) {
	running := []byte("OZONE_HEAPSIZE_MAX=384m\x00CORE-SITE.XML_fs.defaultFS=ofs://omservice/\x00")
	expected := map[string]string{"OZONE_HEAPSIZE_MAX": "384m", "CORE-SITE.XML_fs.defaultFS": "ofs://omservice/"}
	if err := verifyRuntimeEnvironment(running, expected); err != nil {
		t.Fatal(err)
	}
	expected["OZONE_HEAPSIZE_MAX"] = "512m"
	if err := verifyRuntimeEnvironment(running, expected); err == nil {
		t.Fatal("updated ConfigMap incorrectly qualified a surviving stale Pod")
	}
	delete(expected, "OZONE_HEAPSIZE_MAX")
	expected["NEW_SETTING"] = "enabled"
	if err := verifyRuntimeEnvironment(running, expected); err == nil {
		t.Fatal("a newly added ConfigMap key was invented for an old Pod")
	}
}

func TestRuntimeEnvironmentPreservesValuesAndRejectsAmbiguousKeys(t *testing.T) {
	if err := verifyRuntimeEnvironment([]byte("KEY=line=one\nline-two\x00"), map[string]string{"KEY": "line=one\nline-two"}); err != nil {
		t.Fatal(err)
	}
	if err := verifyRuntimeEnvironment([]byte("KEY=one\x00KEY=two\x00"), map[string]string{"KEY": "two"}); err == nil {
		t.Fatal("duplicate process environment was accepted")
	}
}

SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3.13
export LAB_UID := $(shell id -u)
.NOTPARALLEL:
.PHONY: docker-up up test down docker-down status
docker-up up test down docker-down status:
	$(PYTHON) scripts/lab.py $@

.PHONY: check
check:
	$(PYTHON) -m unittest discover -s scripts -p 'test_*.py'

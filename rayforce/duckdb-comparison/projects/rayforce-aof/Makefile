# Project entry points; infrastructure belongs to the enclosing lab.
LAB_DIR := $(abspath $(dir $(lastword $(MAKEFILE_LIST)))/../..)
.DEFAULT_GOAL := help
.NOTPARALLEL:
.PHONY: help docker-up up test down docker-down check-controls
help:
	@echo "Rayforce AOF integrity: make docker-up up test down docker-down (separate invocations)"
docker-up:
	$(MAKE) -C "$(LAB_DIR)" docker-up
up:
	$(MAKE) -C "$(LAB_DIR)" up
test:
	$(MAKE) -C "$(LAB_DIR)" test-aof-integrity
down:
	$(MAKE) -C "$(LAB_DIR)" down
docker-down:
	$(MAKE) -C "$(LAB_DIR)" docker-down
check-controls:
	$(MAKE) -C "$(LAB_DIR)" check-controls

CMAKE ?= cmake
override PROOF_BUILD := .build/aof-proof
.PHONY: build-aof-proof
build-aof-proof:
	@test ! -L aof-proof && test ! -L .build && test ! -L "$(PROOF_BUILD)" || { echo 'Refuse linked AOF proof paths'; exit 1; }
	@links=$$(find aof-proof -type l -print -quit) && test -z "$$links" || { echo 'Refuse linked AOF proof input'; exit 1; }
	@if test -d "$(PROOF_BUILD)"; then \
	  links=$$(find "$(PROOF_BUILD)" -type l -print -quit) && test -z "$$links" || { echo 'Refuse linked AOF proof build contents'; exit 1; }; \
	fi
	$(CMAKE) -S aof-proof -B "$(PROOF_BUILD)"
	$(CMAKE) --build "$(PROOF_BUILD)" --parallel 1

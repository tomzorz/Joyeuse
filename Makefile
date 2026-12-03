# Harman Kardon Invoke Community Firmware — Top-level Makefile
#
# All build outputs go to build/ in the repo root.
#
# On Windows, Linux tasks route through WSL automatically.
# On Linux (native or CI), everything runs directly.

SHELL := bash

# Auto-detect OS: on Windows, route Linux commands through WSL.
# On Linux (native or CI), run directly.
IS_WINDOWS := $(shell uname -s 2>/dev/null | grep -qi mingw && echo 1 || (uname -s 2>/dev/null | grep -qi msys && echo 1 || echo 0))

ifeq ($(IS_WINDOWS),1)
  # Windows: delegate Linux tasks to WSL with login shell for PATH
  WSL := wsl.exe -d Ubuntu -u root -- bash -lc
  REPO_WIN := $(CURDIR)
  REPO_WSL = $(shell wsl.exe -d Ubuntu -- bash -c "wslpath '$(CURDIR)'" 2>/dev/null)
  RUN_LINUX = $(WSL) "cd '$(REPO_WSL)' && $(1)"
else
  # Linux (native, CI, WSL shell): run directly
  RUN_LINUX = bash -lc "cd '$(CURDIR)' && $(1)"
endif

.PHONY: help test lint tls firmware wasm joyeuse kernel kernel-vendor kexec download clean clean-kernel clean-kernel-vendor clean-kexec clean-all distclean verify check-wsl

# Default target — show usage
.DEFAULT_GOAL := help

# Verify WSL is available (Windows only — Linux skips this)
check-wsl:
ifeq ($(IS_WINDOWS),1)
	@if [ -z "$(REPO_WSL)" ]; then \
		echo "ERROR: Could not detect WSL path for $(REPO_WIN)"; \
		echo "  Ensure WSL Ubuntu is running: wsl -d Ubuntu echo ok"; \
		echo "  Or set REPO_WSL manually: make REPO_WSL=/mnt/c/path/to/HKInvoke firmware"; \
		exit 1; \
	fi
endif

help:
	@echo "Harman Kardon Invoke Community Firmware"
	@echo ""
	@echo "Targets:"
	@echo "  make joyeuse           Build WASM dashboard + ARM binary"
	@echo "  make firmware         Build full firmware image"
	@echo "  make tls              Create the TLS fallback pair in build/tls/"
	@echo "  make wasm             Build WASM web dashboard only"
	@echo "  make test             Run Rust tests"
	@echo "  make lint             rustfmt --check + clippy gate"
	@echo "  make kernel          Build 6.1 kernel for kexec"
	@echo "  make kernel-vendor    Build vendor 3.8.13 kernel"
	@echo "  make kexec            Build kexec module + tools"
	@echo "  make download         Set up stock firmware image"
	@echo "  make verify           Check for credential leaks"
	@echo "  make clean            Remove build/ and Cargo artifacts"
	@echo "  make clean-all        Clean everything"
	@echo ""
	@echo "Workflow:  make download, make firmware, flash"
	@echo "Output:    build/joyeuse, build/firmware/"

test:
	cd joyeuse && cargo test --workspace

# Format + lint gate: rustfmt --check first, then clippy. The -A lints are deferred
# refactors, not bugs. joyeuse-wasm is linted on its wasm32 target and kept warning-clean on purpose: nightly-2025-12-07's
# diagnostic renderer ICEs while drawing wasm warning spans, so any new wasm warning
# surfaces as a clippy ICE — keeping it at zero means there is nothing to render and no ICE.
lint:
	cd joyeuse && cargo fmt --all --check
	cd joyeuse && cargo clippy --workspace --exclude joyeuse-wasm --all-targets -- \
		-D warnings \
		-A clippy::too_many_arguments -A clippy::type_complexity -A clippy::large_enum_variant \
		-A clippy::needless_range_loop -A clippy::manual_async_fn -A clippy::wrong_self_convention
	cd joyeuse && cargo clippy -p joyeuse-wasm --target wasm32-unknown-unknown --all-targets -- \
		-D warnings \
		-A clippy::too_many_arguments -A clippy::type_complexity -A clippy::needless_range_loop

firmware: joyeuse check-wsl
	$(call RUN_LINUX,bash scripts/build/build_firmware.sh)

# TLS fallback pair for the firmware image (git-ignored). `make firmware` runs
# this too; run it by hand to inspect or replace the files first.
tls:
	bash scripts/build/gen_tls_fallback.sh

wasm:
	wasm-pack build joyeuse/crates/joyeuse-wasm --target web --out-dir ../../web/pkg

joyeuse: wasm
	bash scripts/build/build_joyeuse.sh

kernel: check-wsl
	$(call RUN_LINUX,bash scripts/build/build_kernel.sh)

kernel-vendor: check-wsl
	$(call RUN_LINUX,bash scripts/build/build_kernel_vendor.sh)

kexec: check-wsl
	$(call RUN_LINUX,bash scripts/build/build_kexec.sh)

download: check-wsl
	$(call RUN_LINUX,bash scripts/build/download_firmware.sh)

clean:
	rm -rf build
	cd joyeuse && cargo clean 2>/dev/null; true
	rm -rf joyeuse/web/pkg

clean-kernel: check-wsl
	$(call RUN_LINUX,bash scripts/build/build_kernel.sh clean)

clean-kernel-vendor: check-wsl
	$(call RUN_LINUX,bash scripts/build/build_kernel_vendor.sh clean)

clean-kexec: check-wsl
	$(call RUN_LINUX,bash scripts/build/build_kexec.sh clean)

clean-all: clean clean-kernel clean-kernel-vendor clean-kexec

distclean: clean-all
	@echo "=== Removing build directory ==="
	$(call RUN_LINUX,rm -rf ~/hkinvoke-build)
	@echo "Done"

verify:
	bash scripts/verify.sh $(VERIFY_ARGS)

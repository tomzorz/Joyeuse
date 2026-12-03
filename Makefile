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

.PHONY: help test lint lint-app tls firmware wasm joyeuse app-dist app-icons app app-dev app-android app-android-dev kernel kernel-vendor kexec download clean clean-kernel clean-kernel-vendor clean-kexec clean-all distclean verify check-wsl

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
	@echo "  make lint             Run clippy (deny warnings)"
	@echo "  make lint-app         Clippy gate for the desktop app"
	@echo "  make app              Build desktop app"
	@echo "  make app-dev          Run desktop app in dev mode"
	@echo "  make app-android      Build Android app"
	@echo "  make app-android-dev  Run Android app in dev mode"
	@echo "  make kernel           Build 6.1 kernel for kexec"
	@echo "  make kernel-vendor    Build vendor 3.8.13 kernel"
	@echo "  make kexec            Build kexec module + tools"
	@echo "  make download         Set up stock firmware image"
	@echo "  make verify           Check for credential leaks"
	@echo "  make clean            Remove build/ and Cargo artifacts"
	@echo "  make clean-all        Clean everything"
	@echo ""
	@echo "Workflow:  make download, make firmware, flash"
	@echo "Output:    build/joyeuse, build/firmware/, build/desktop/, build/android/"

test:
	cd joyeuse && cargo test --workspace --exclude joyeuse-app

# Format + lint gate: rustfmt --check first, then clippy. The -A lints are deferred
# refactors, not bugs. joyeuse-app is excluded (Tauri needs system GTK/webkit). joyeuse-wasm
# is linted on its wasm32 target and kept warning-clean on purpose: nightly-2025-12-07's
# diagnostic renderer ICEs while drawing wasm warning spans, so any new wasm warning
# surfaces as a clippy ICE — keeping it at zero means there is nothing to render and no ICE.
lint:
	cd joyeuse && cargo fmt --all --check
	cd joyeuse && cargo clippy --workspace --exclude joyeuse-app --exclude joyeuse-wasm --all-targets -- \
		-D warnings \
		-A clippy::too_many_arguments -A clippy::type_complexity -A clippy::large_enum_variant \
		-A clippy::needless_range_loop -A clippy::manual_async_fn -A clippy::wrong_self_convention
	cd joyeuse && cargo clippy -p joyeuse-wasm --target wasm32-unknown-unknown --all-targets -- \
		-D warnings \
		-A clippy::too_many_arguments -A clippy::type_complexity -A clippy::needless_range_loop

# Clippy gate for the desktop app, kept out of `lint` because it needs Tauri's system
# packages (WebKitGTK and friends on Linux). The app embeds build/app-dist when it
# compiles, so run `make app-dist` first; CI uses a placeholder page instead.
lint-app:
	cd joyeuse && cargo clippy -p joyeuse-app --all-targets -- -D warnings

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

# Assemble web dashboard + branding into build/app-dist/ for Tauri
app-dist: wasm
	@echo "=== Assembling app-dist ==="
	rm -rf build/app-dist
	mkdir -p build/app-dist/branding
	cp -r joyeuse/web/* build/app-dist/
	cp branding/*.png build/app-dist/branding/

app-icons:
	@echo "=== Generating Tauri app icons ==="
	cd joyeuse/crates/joyeuse-app && cargo tauri icon ../../../branding/app-icon-dark.png

app: app-dist app-icons
	@# Clear WebView2 cache to prevent stale frontend content
	-taskkill //F //IM msedgewebview2.exe 2>/dev/null; true
	rm -rf "$(LOCALAPPDATA)/com.joyeuse.speaker" 2>/dev/null; true
	cd joyeuse/crates/joyeuse-app && cargo tauri build
	@echo "=== Collecting desktop build outputs ==="
	mkdir -p build/desktop
	cp -f joyeuse/target/release/bundle/msi/*.msi build/desktop/ 2>/dev/null; true
	cp -f joyeuse/target/release/bundle/nsis/*-setup.exe build/desktop/ 2>/dev/null; true
	cp -f joyeuse/target/release/bundle/dmg/*.dmg build/desktop/ 2>/dev/null; true
	cp -f joyeuse/target/release/bundle/deb/*.deb build/desktop/ 2>/dev/null; true
	cp -f joyeuse/target/release/bundle/appimage/*.AppImage build/desktop/ 2>/dev/null; true
	@echo "  Output: build/desktop/"
	@ls -lh build/desktop/

app-dev: app-dist app-icons
	cd joyeuse/crates/joyeuse-app && cargo tauri dev

ANDROID_BUILD_TOOLS = $(shell ls -d "$(LOCALAPPDATA)/Android/Sdk/build-tools"/*/ 2>/dev/null | tail -1)

app-android: app-dist app-icons
	cd joyeuse/crates/joyeuse-app && cargo tauri android build
	@echo "=== Signing and collecting Android build ==="
	mkdir -p build/android
	@if [ ! -f build/joyeuse-debug.keystore ]; then \
		echo "  Generating debug keystore..."; \
		keytool -genkeypair \
			-keystore "$(CURDIR)\build\joyeuse-debug.keystore" \
			-alias joyeuse -keyalg RSA -keysize 2048 -validity 10000 \
			-storepass joyeuse123 -keypass joyeuse123 \
			-dname "CN=Joyeuse Debug, O=Joyeuse, C=US" 2>/dev/null; \
	fi
	"$(ANDROID_BUILD_TOOLS)zipalign.exe" -f 4 \
		"$(CURDIR)\joyeuse\crates\joyeuse-app\gen\android\app\build\outputs\apk\universal\release\app-universal-release-unsigned.apk" \
		"$(CURDIR)\build\android\app-aligned.apk"
	"$(ANDROID_BUILD_TOOLS)apksigner.bat" sign \
		--ks "$(CURDIR)\build\joyeuse-debug.keystore" \
		--ks-key-alias joyeuse --ks-pass pass:joyeuse123 --key-pass pass:joyeuse123 \
		--out "$(CURDIR)\build\android\Joyeuse.apk" \
		"$(CURDIR)\build\android\app-aligned.apk"
	rm -f build/android/app-aligned.apk
	cp -f joyeuse/crates/joyeuse-app/gen/android/app/build/outputs/bundle/universalRelease/*.aab build/android/ 2>/dev/null; true
	@echo "  Output: build/android/"
	@ls -lh build/android/

app-android-dev: app-dist app-icons
	cd joyeuse/crates/joyeuse-app && cargo tauri android dev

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

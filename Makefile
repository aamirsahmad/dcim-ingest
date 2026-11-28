.PHONY: help build release install run dry-run test lint format check package clean

help:
	@echo "dcim-ingest - Makefile"
	@echo ""
	@echo "Available targets:"
	@echo "  make build      - Build debug binary"
	@echo "  make release    - Build optimized release binary"
	@echo "  make install    - Install dcim-ingest into ~/.cargo/bin"
	@echo "  make run        - Run the import tool (requires DEST=path)"
	@echo "  make dry-run    - Preview without copying (requires DEST=path)"
	@echo "  make test       - Run unit and integration tests"
	@echo "  make lint       - Run cargo clippy with warnings denied"
	@echo "  make format     - Format code with rustfmt"
	@echo "  make check      - Check formatting, run clippy, and run tests"
	@echo "  make package    - Verify crates.io package (cargo package --list)"
	@echo "  make clean      - Remove build artifacts"
	@echo ""
	@echo "Usage examples:"
	@echo "  make install"
	@echo "  make run DEST=~/Pictures/Camera"
	@echo "  make dry-run DEST=~/Pictures/Camera"
	@echo "  make run DEST=~/Pictures/Camera SOURCE=/Volumes/SD_CARD/DCIM"

build:
	cargo build

release:
	cargo build --release

install:
	cargo install --path .

run:
	@if [ -z "$(DEST)" ]; then \
		echo "Error: DEST not specified."; \
		echo "Usage: make run DEST=~/Pictures/Camera"; \
		exit 1; \
	fi
	@if [ -n "$(SOURCE)" ] && [ -n "$(VIDEO_SOURCE)" ]; then \
		cargo run -- --source "$(SOURCE)" --video-source "$(VIDEO_SOURCE)" "$(DEST)"; \
	elif [ -n "$(SOURCE)" ]; then \
		cargo run -- --source "$(SOURCE)" "$(DEST)"; \
	else \
		cargo run -- "$(DEST)"; \
	fi

dry-run:
	@if [ -z "$(DEST)" ]; then \
		echo "Error: DEST not specified."; \
		echo "Usage: make dry-run DEST=~/Pictures/Camera"; \
		exit 1; \
	fi
	@if [ -n "$(SOURCE)" ] && [ -n "$(VIDEO_SOURCE)" ]; then \
		cargo run -- --dry-run --source "$(SOURCE)" --video-source "$(VIDEO_SOURCE)" "$(DEST)"; \
	elif [ -n "$(SOURCE)" ]; then \
		cargo run -- --dry-run --source "$(SOURCE)" "$(DEST)"; \
	else \
		cargo run -- --dry-run "$(DEST)"; \
	fi

test:
	cargo test

lint:
	cargo clippy --all-targets -- -D warnings

format:
	cargo fmt

check:
	cargo fmt -- --check
	cargo clippy --all-targets -- -D warnings
	cargo test

package:
	cargo package --list

clean:
	cargo clean

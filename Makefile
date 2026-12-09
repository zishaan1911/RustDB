.PHONY: build release test lint fmt run cli ui docker up clean

build:
	cargo build --workspace

release:
	cargo build --release --locked --workspace

test:
	cargo test --workspace

lint:
	cargo clippy --all-targets

fmt:
	cargo fmt --all

run:
	cargo run -p rustdb-server

cli:
	cargo run -p rustdb-cli

ui:
	cd frontend && npm ci && npm run build

docker:
	docker build -t rustdb:latest .

up:
	docker compose up -d

clean:
	cargo clean
	rm -rf frontend/dist

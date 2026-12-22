# make build, check, install, uninstall; DESTDIR and PREFIX are honoured (see README.md).
# The vendor config stays under VENDORDIR whatever PREFIX is; nothing is enabled.

PREFIX    ?= /usr
BINDIR    ?= $(PREFIX)/bin
LIBDIR    ?= $(PREFIX)/lib
UNITDIR   ?= $(LIBDIR)/systemd/system
VENDORDIR ?= /usr/lib
SYSCONFDIR ?= /etc

CARGO      ?= cargo
TARGET_DIR  = $(if $(CARGO_TARGET_DIR),$(CARGO_TARGET_DIR),target)
BINARY      = $(TARGET_DIR)/release/stateguard

UNITS = $(notdir $(wildcard dist/usr/lib/systemd/system/*))

.PHONY: build check install uninstall

build:
	$(CARGO) build --release --locked

check:
	$(CARGO) fmt --check
	$(CARGO) clippy --all-targets -- -D warnings
	$(CARGO) test --locked

install:
	@test -x '$(BINARY)' || { echo "$(BINARY) is missing: run 'make build' first" >&2; exit 1; }
	install -D -m 0755 '$(BINARY)' '$(DESTDIR)$(BINDIR)/stateguard'
	install -d -m 0755 '$(DESTDIR)$(UNITDIR)'
	for u in $(UNITS); do \
	  sed 's|/usr/bin/stateguard|$(BINDIR)/stateguard|g' "dist/usr/lib/systemd/system/$$u" > '$(DESTDIR)$(UNITDIR)'/"$$u" && \
	  chmod 0644 '$(DESTDIR)$(UNITDIR)'/"$$u" || exit 1; \
	done
	install -D -m 0644 dist/usr/lib/stateguard/config.toml '$(DESTDIR)$(VENDORDIR)/stateguard/config.toml'
	install -D -m 0644 dist/usr/lib/tmpfiles.d/stateguard.conf '$(DESTDIR)$(VENDORDIR)/tmpfiles.d/stateguard.conf'

uninstall:
	rm -f '$(DESTDIR)$(BINDIR)/stateguard'
	for u in $(UNITS); do \
	  rm -f '$(DESTDIR)$(UNITDIR)'/"$$u"; \
	  find '$(DESTDIR)$(SYSCONFDIR)/systemd/system' -lname "*/$$u" -delete 2>/dev/null || true; \
	done
	rm -f '$(DESTDIR)$(VENDORDIR)/stateguard/config.toml' '$(DESTDIR)$(VENDORDIR)/tmpfiles.d/stateguard.conf'
	-rmdir '$(DESTDIR)$(VENDORDIR)/stateguard'

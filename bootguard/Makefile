# make build, check, install, uninstall; DESTDIR and PREFIX are honoured (see README.md).
# The vendor config and kargs.d stay under VENDORDIR whatever PREFIX is; nothing is enabled.

PREFIX     ?= /usr
BINDIR     ?= $(PREFIX)/bin
LIBDIR     ?= $(PREFIX)/lib
UNITDIR    ?= $(LIBDIR)/systemd/system
VENDORDIR  ?= /usr/lib
SYSCONFDIR ?= /etc

CARGO      ?= cargo
TARGET_DIR  = $(if $(CARGO_TARGET_DIR),$(CARGO_TARGET_DIR),target)
BINARY      = $(TARGET_DIR)/release/bootguard

UNITS       = $(notdir $(wildcard dist/usr/lib/systemd/system/*.service))

.PHONY: build check install uninstall

build:
	$(CARGO) build --release --locked

check:
	$(CARGO) fmt --check
	$(CARGO) clippy --all-targets -- -D warnings
	$(CARGO) test --locked

install:
	@test -x '$(BINARY)' || { echo "$(BINARY) is missing: run 'make build' first" >&2; exit 1; }
	install -D -m 0755 '$(BINARY)' '$(DESTDIR)$(BINDIR)/bootguard'
	install -d -m 0755 '$(DESTDIR)$(UNITDIR)'
	for u in $(UNITS); do \
	  sed 's|/usr/bin/bootguard|$(BINDIR)/bootguard|g' "dist/usr/lib/systemd/system/$$u" > '$(DESTDIR)$(UNITDIR)'/"$$u" && \
	  chmod 0644 '$(DESTDIR)$(UNITDIR)'/"$$u" || exit 1; \
	done
	install -D -m 0644 dist/usr/lib/bootguard/bootguard.conf '$(DESTDIR)$(VENDORDIR)/bootguard/bootguard.conf'
	install -D -m 0644 dist/usr/lib/bootc/kargs.d/30-bootguard.toml '$(DESTDIR)$(VENDORDIR)/bootc/kargs.d/30-bootguard.toml'
	install -d -m 0755 '$(DESTDIR)$(SYSCONFDIR)/systemd/system'
	ln -sfn /dev/null '$(DESTDIR)$(SYSCONFDIR)/systemd/system/systemd-bless-boot.service'

uninstall:
	rm -f '$(DESTDIR)$(BINDIR)/bootguard'
	for u in $(UNITS); do \
	  rm -f '$(DESTDIR)$(UNITDIR)'/"$$u"; \
	  find '$(DESTDIR)$(SYSCONFDIR)/systemd/system' -lname "*/$$u" -delete 2>/dev/null || true; \
	done
	rm -f '$(DESTDIR)$(VENDORDIR)/bootguard/bootguard.conf' '$(DESTDIR)$(VENDORDIR)/bootc/kargs.d/30-bootguard.toml'
	-rmdir '$(DESTDIR)$(VENDORDIR)/bootguard' '$(DESTDIR)$(VENDORDIR)/bootc/kargs.d' '$(DESTDIR)$(VENDORDIR)/bootc'
	@if [ "$$(readlink '$(DESTDIR)$(SYSCONFDIR)/systemd/system/systemd-bless-boot.service')" = /dev/null ]; then \
	  rm -f '$(DESTDIR)$(SYSCONFDIR)/systemd/system/systemd-bless-boot.service'; fi

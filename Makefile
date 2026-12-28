PREFIX ?= /usr
BINDIR ?= $(PREFIX)/bin
DATADIR ?= $(PREFIX)/share
WAYLAND_SESSION_DIR ?= $(DATADIR)/wayland-sessions
POLKIT_RULES_DIR ?= $(DATADIR)/polkit-1/rules.d
DOCDIR ?= $(DATADIR)/doc/foxycat-dm
DESTDIR ?=
CARGO ?= cargo

.PHONY: all build test install install-files install-binary uninstall

all: build

build:
	$(CARGO) build --release

test:
	$(CARGO) fmt --all -- --check
	$(CARGO) clippy --all-targets -- -D warnings
	$(CARGO) test

install-files:
	install -Dm644 packaging/foxycat.desktop $(DESTDIR)$(WAYLAND_SESSION_DIR)/foxycat.desktop
	install -Dm644 packaging/50-foxycat-dm.rules $(DESTDIR)$(POLKIT_RULES_DIR)/50-foxycat-dm.rules
	install -Dm644 packaging/greetd-config.toml $(DESTDIR)$(DOCDIR)/greetd-config.toml

install-binary:
	install -Dm755 target/release/foxycat-dm $(DESTDIR)$(BINDIR)/foxycat-dm

install: build install-files install-binary

uninstall:
	rm -f $(DESTDIR)$(BINDIR)/foxycat-dm
	rm -f $(DESTDIR)$(WAYLAND_SESSION_DIR)/foxycat.desktop
	rm -f $(DESTDIR)$(POLKIT_RULES_DIR)/50-foxycat-dm.rules
	rm -f $(DESTDIR)$(DOCDIR)/greetd-config.toml

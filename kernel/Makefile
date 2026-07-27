KERNEL_RELEASE ?= $(shell uname -r)
KDIR ?= /lib/modules/$(KERNEL_RELEASE)/build

.PHONY: all modules clean help

all: modules

modules:
	@test -d "$(KDIR)" || { echo "kernel build tree not found: $(KDIR)" >&2; exit 2; }
	$(MAKE) -C "$(KDIR)" M="$(CURDIR)" modules

clean:
	@if test -d "$(KDIR)"; then $(MAKE) -C "$(KDIR)" M="$(CURDIR)" clean; fi

help:
	@printf '%s\n' 'Use scripts/kernel/build-local.sh for the pinned SteamOS container build.'

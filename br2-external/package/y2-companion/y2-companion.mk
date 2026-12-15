################################################################################
# y2-companion: multicall Rust backend for Y2Allen
################################################################################
Y2_COMPANION_VERSION := $(shell git -C $(BR2_EXTERNAL_Y2ALLEN_PATH)/.. rev-parse --short=12 HEAD:y2-companion 2>/dev/null || echo dev)
Y2_COMPANION_SITE = $(BR2_EXTERNAL_Y2ALLEN_PATH)/../y2-companion
Y2_COMPANION_SITE_METHOD = local
Y2_COMPANION_LICENSE = MIT
Y2_COMPANION_CARGO ?= $(HOME)/.cargo/bin/cargo
Y2_COMPANION_OVERRIDE_SRCDIR_RSYNC_EXCLUSIONS = --exclude=/target
Y2_COMPANION_REDISTRIBUTE = NO
Y2_COMPANION_LOCAL_CACHE = $(filter 1,$(Y2_LOCAL_CARGO_CACHE))
Y2_COMPANION_TARGET_DIR = $(if $(Y2_COMPANION_LOCAL_CACHE),$(abspath $(BR2_EXTERNAL_Y2LINUX_PATH)/../.cache/cargo-target/y2-companion),$(@D)/target)

define Y2_COMPANION_BUILD_CMDS
	cd $(@D) && PATH="$(dir $(Y2_COMPANION_CARGO)):$(BR_PATH)" \
		$(if $(Y2_COMPANION_LOCAL_CACHE),CARGO_TARGET_DIR="$(Y2_COMPANION_TARGET_DIR)") \
		Y2_BUILDROOT_OUTPUT="$(BASE_DIR)" Y2_BUILDROOT_HOST="$(HOST_DIR)" \
		sh tools/cross.sh
endef

define Y2_COMPANION_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(Y2_COMPANION_TARGET_DIR)/armv7-unknown-linux-gnueabihf/release/y2-companion \
		$(TARGET_DIR)/usr/sbin/y2-companion
	mkdir -p $(TARGET_DIR)/usr/bin
	ln -sfn ../sbin/y2-companion $(TARGET_DIR)/usr/bin/y2-gifts
	ln -sfn ../sbin/y2-companion $(TARGET_DIR)/usr/bin/y2-backup
	ln -sfn ../sbin/y2-companion $(TARGET_DIR)/usr/bin/y2-restore
endef

$(eval $(generic-package))

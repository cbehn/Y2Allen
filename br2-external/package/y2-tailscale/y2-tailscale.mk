################################################################################
#
# y2-tailscale: stripped multicall tailscale.combined binary
#
################################################################################

Y2_TAILSCALE_VERSION = 1.78.1
Y2_TAILSCALE_SITE = $(call github,tailscale,tailscale,v$(Y2_TAILSCALE_VERSION))
Y2_TAILSCALE_LICENSE = BSD-3-Clause
Y2_TAILSCALE_LICENSE_FILES = LICENSE
Y2_TAILSCALE_GOMOD = tailscale.com
Y2_TAILSCALE_BUILD_TARGETS = cmd/tailscaled
Y2_TAILSCALE_BIN_NAME = tailscale.combined
Y2_TAILSCALE_GO_ENV = CGO_ENABLED=0 GOPROXY=https://proxy.golang.org,direct
Y2_TAILSCALE_TAGS = \
	ts_include_cli \
	ts_omit_aws \
	ts_omit_kube \
	ts_omit_bird \
	ts_omit_drive \
	ts_omit_webclient \
	ts_omit_taildrop \
	ts_omit_serve \
	ts_omit_ssh \
	ts_omit_tap \
	ts_omit_capture \
	ts_omit_completion
Y2_TAILSCALE_LDFLAGS = \
	-s -w \
	-X tailscale.com/version.longStamp=$(Y2_TAILSCALE_VERSION) \
	-X tailscale.com/version.shortStamp=$(Y2_TAILSCALE_VERSION)

define Y2_TAILSCALE_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(@D)/bin/tailscale.combined \
		$(TARGET_DIR)/usr/sbin/tailscale.combined
	mkdir -p $(TARGET_DIR)/usr/bin
	ln -sfn tailscale.combined $(TARGET_DIR)/usr/sbin/tailscaled
	ln -sfn ../sbin/tailscale.combined $(TARGET_DIR)/usr/bin/tailscale
endef

$(eval $(golang-package))

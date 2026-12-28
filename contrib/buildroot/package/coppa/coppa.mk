################################################################################
#
# coppa
#
################################################################################

COPPA_VERSION = 0.13.0
COPPA_SITE = https://github.com/HagaleTechnologies/coppa/releases/download/v$(COPPA_VERSION)
COPPA_SOURCE = coppa-$(COPPA_VERSION)-armv7-unknown-linux-gnueabihf.tar.gz
COPPA_LICENSE = MIT or Apache-2.0
COPPA_LICENSE_FILES = LICENSE-MIT LICENSE-APACHE THIRD-PARTY-LICENSES.txt
COPPA_DEPENDENCIES = alsa-lib

define COPPA_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(@D)/coppad $(TARGET_DIR)/usr/bin/coppad
	$(INSTALL) -D -m 0755 $(@D)/coppa $(TARGET_DIR)/usr/bin/coppa
	$(INSTALL) -D -m 0644 $(COPPA_PKGDIR)/coppad.toml.default \
		$(TARGET_DIR)/usr/share/coppa/coppad.toml.default
endef

define COPPA_INSTALL_INIT_SYSV
	$(INSTALL) -D -m 0755 $(COPPA_PKGDIR)/S97coppad $(TARGET_DIR)/etc/init.d/S97coppad
endef

$(eval $(generic-package))

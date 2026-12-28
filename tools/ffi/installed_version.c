/*
 * COP-277: checks an installed coppa against its pkg-config file. Build with
 *   cc installed_version.c -DCOPPA_PC_VERSION="\"$(pkg-config --modversion coppa)\"" \
 *      $(pkg-config --cflags --libs coppa)
 * It exits 0 only if the library's version equals coppa.pc's Version and the
 * library's C ABI matches the major and minor of the header it was built with.
 */
#include <coppa/coppa.h>

#include <stdio.h>
#include <string.h>

#ifndef COPPA_PC_VERSION
#error "define COPPA_PC_VERSION as pkg-config --modversion coppa, quoted"
#endif

int main(void) {
    const char *version = coppa_version();
    uint32_t abi = coppa_abi_version();
    uint32_t major = abi >> 16;
    uint32_t minor = abi & 0xFFFFu;
    printf("coppa_version=%s abi=%u.%u header=%u.%u pc=%s\n", version, (unsigned)major,
           (unsigned)minor, (unsigned)COPPA_ABI_VERSION_MAJOR, (unsigned)COPPA_ABI_VERSION_MINOR,
           COPPA_PC_VERSION);
    if (strcmp(version, COPPA_PC_VERSION) != 0) {
        fprintf(stderr, "coppa_version() is %s but coppa.pc says %s\n", version, COPPA_PC_VERSION);
        return 1;
    }
    if (major != COPPA_ABI_VERSION_MAJOR || minor != COPPA_ABI_VERSION_MINOR) {
        fprintf(stderr, "library ABI %u.%u does not match the header's %u.%u\n", (unsigned)major,
                (unsigned)minor, (unsigned)COPPA_ABI_VERSION_MAJOR,
                (unsigned)COPPA_ABI_VERSION_MINOR);
        return 1;
    }
    return 0;
}

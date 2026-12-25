#include <stddef.h>
#include <sys/sysctl.h>

static inline int rustfs_boot_session(char *buffer, size_t capacity) {
    return sysctlbyname("kern.bootsessionuuid", buffer, &capacity, NULL, 0);
}

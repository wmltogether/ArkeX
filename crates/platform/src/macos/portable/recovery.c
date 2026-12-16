#include <errno.h>
#include <libproc.h>
#include <signal.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int camera_claimant(const char *path) {
    return strcmp(path, "/usr/libexec/ptpcamerad") == 0 ||
        strcmp(path, "/System/Library/Frameworks/ImageCaptureCore.framework/Versions/A/"
                     "XPCServices/mscamerad-xpc.xpc/Contents/MacOS/mscamerad-xpc") == 0;
}

// Called only after a failed MTP claim. Resolve all candidates before signalling so the caller
// can immediately retry opening USB; launchd can restart the camera services within milliseconds.
int arkex_mtp_release_camera_claimants(void) {
    int wanted = proc_listpids(PROC_UID_ONLY, getuid(), NULL, 0);
    if (wanted <= 0) {
        return 0;
    }
    pid_t *pids = calloc((size_t)wanted / sizeof(pid_t) + 128, sizeof(pid_t));
    if (pids == NULL) {
        return -ENOMEM;
    }
    size_t capacity = (size_t)wanted / sizeof(pid_t) + 128;
    int bytes = proc_listpids(PROC_UID_ONLY, getuid(), pids, (int)(capacity * sizeof(pid_t)));
    size_t count = bytes > 0 ? (size_t)bytes / sizeof(pid_t) : 0;
    size_t selected = 0;
    for (size_t i = 0; i < count; ++i) {
        char path[PROC_PIDPATHINFO_MAXSIZE] = {0};
        if (pids[i] > 0 && proc_pidpath(pids[i], path, sizeof(path)) > 0 && camera_claimant(path)) {
            pids[selected++] = pids[i];
        }
    }
    int stopped = 0;
    for (size_t i = 0; i < selected; ++i) {
        // Recheck identity at the signalling boundary: a PID can exit or be reused after enumeration.
        struct proc_bsdinfo info = {0};
        char path[PROC_PIDPATHINFO_MAXSIZE] = {0};
        if (proc_pidinfo(pids[i], PROC_PIDTBSDINFO, 0, &info, sizeof(info)) != sizeof(info) ||
            info.pbi_uid != getuid() ||
            proc_pidpath(pids[i], path, sizeof(path)) <= 0 || !camera_claimant(path)) {
            continue;
        }
        // These services ignore SIGTERM while holding USB. SIGKILL releases their current-user
        // handles; launchd remains enabled and can restart them. No persistent service state changes.
        if (kill(pids[i], SIGKILL) == 0) {
            ++stopped;
        }
    }
    free(pids);
    return stopped;
}

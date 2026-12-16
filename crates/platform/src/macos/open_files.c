// Compile against the selected SDK's libproc layouts rather than duplicating their ABI in Rust.
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <libproc.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <sys/proc_info.h>
#include <sys/stat.h>
#include <unistd.h>

typedef bool (*visitor)(void *context, uint64_t dev, uint64_t ino);

// Closed descriptors and exited processes are expected races. Other failures leave a gap
// in coverage, but we can still find a positive match in another process.
static bool visit_descriptors(pid_t pid, bool writers_only, visitor visit, void *context,
                              bool *complete) {
    errno = 0;
    int wanted = proc_pidinfo(pid, PROC_PIDLISTFDS, 0, NULL, 0);
    const int slack = 64 * (int)sizeof(struct proc_fdinfo);
    if (wanted <= 0 || wanted > INT_MAX - slack) {
        if (wanted > 0 || errno != ESRCH) {
            *complete = false;
        }
        return false;
    }
    int capacity = wanted + slack;
    struct proc_fdinfo *fds = malloc((size_t)capacity);
    if (fds == NULL) {
        *complete = false;
        return false;
    }
    errno = 0;
    int bytes = proc_pidinfo(pid, PROC_PIDLISTFDS, 0, fds, capacity);
    if (bytes <= 0 || bytes > capacity) {
        if (bytes > 0 || errno != ESRCH) {
            *complete = false;
        }
        free(fds);
        return false;
    }
    if (bytes == capacity || (size_t)bytes % sizeof(*fds) != 0) {
        *complete = false;
    }
    bool stop = false;
    for (size_t f = 0; f < (size_t)bytes / sizeof(*fds); f++) {
        if (fds[f].proc_fdtype != PROX_FDTYPE_VNODE) {
            continue;
        }
        struct vnode_fdinfo info = {0};
        errno = 0;
        int size = proc_pidfdinfo(pid, fds[f].proc_fd, PROC_PIDFDVNODEINFO, &info, sizeof(info));
        if (size != (int)sizeof(info)) {
            if (size > 0 || (errno != ESRCH && errno != EBADF)) {
                *complete = false;
            }
            continue;
        }
        if (S_ISREG(info.pvi.vi_stat.vst_mode) && (!writers_only || (info.pfi.fi_openflags & FWRITE))
            && visit(context, info.pvi.vi_stat.vst_dev, info.pvi.vi_stat.vst_ino)) {
            stop = true;
            break;
        }
    }
    free(fds);
    return stop;
}

// Only a full walk of the current user's descriptors returns true. A full buffer can mean
// truncation even when the initial size query succeeded.
bool arkex_scan_open_files(bool writers_only, visitor visit, void *context) {
    int wanted = proc_listpids(PROC_UID_ONLY, getuid(), NULL, 0);
    const int slack = 128 * (int)sizeof(pid_t);
    if (wanted <= 0 || wanted > INT_MAX - slack) {
        return false;
    }
    int capacity = wanted + slack;
    pid_t *pids = malloc((size_t)capacity);
    if (pids == NULL) {
        return false;
    }
    int bytes = proc_listpids(PROC_UID_ONLY, getuid(), pids, capacity);
    if (bytes <= 0 || bytes > capacity) {
        free(pids);
        return false;
    }
    bool complete = bytes < capacity && (size_t)bytes % sizeof(pid_t) == 0;
    for (size_t p = 0; p < (size_t)bytes / sizeof(pid_t); p++) {
        if (pids[p] <= 0) {
            complete = false;
        } else if (visit_descriptors(pids[p], writers_only, visit, context, &complete)) {
            complete = false;
            break;
        }
    }
    free(pids);
    return complete;
}

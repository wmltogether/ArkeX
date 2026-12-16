// Compile against the selected SDK's libproc layouts rather than duplicating their ABI in Rust.
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <libproc.h>
#include <stdint.h>
#include <stdlib.h>
#include <sys/proc_info.h>
#include <sys/stat.h>
#include <unistd.h>

struct arkex_write_target {
    uint64_t dev;
    uint64_t ino;
};

static int compare_target(const void *left, const void *right) {
    const struct arkex_write_target *a = left;
    const struct arkex_write_target *b = right;
    if (a->dev != b->dev) {
        return a->dev < b->dev ? -1 : 1;
    }
    return a->ino == b->ino ? 0 : (a->ino < b->ino ? -1 : 1);
}

// Returns the matching target index + 1, zero for no visible writer, or -1 on allocation failure.
// Processes the caller cannot inspect are skipped, as are descriptors closed during the query.
int arkex_written_among(const struct arkex_write_target *targets, size_t count) {
    if (count == 0 || count > INT_MAX) {
        return 0;
    }
    int wanted = proc_listpids(PROC_UID_ONLY, getuid(), NULL, 0);
    if (wanted <= 0) {
        return 0;
    }
    const int slack = 128 * (int)sizeof(pid_t);
    if (wanted > INT_MAX - slack) {
        errno = EOVERFLOW;
        return -1;
    }
    int capacity = wanted + slack;
    pid_t *pids = malloc((size_t)capacity);
    if (pids == NULL) {
        return -1;
    }
    int bytes = proc_listpids(PROC_UID_ONLY, getuid(), pids, capacity);
    int result = 0;
    for (size_t p = 0; bytes > 0 && p < (size_t)bytes / sizeof(pid_t); p++) {
        if (pids[p] <= 0) {
            continue;
        }
        int fd_bytes = proc_pidinfo(pids[p], PROC_PIDLISTFDS, 0, NULL, 0);
        const int fd_slack = 64 * (int)sizeof(struct proc_fdinfo);
        if (fd_bytes <= 0 || fd_bytes > INT_MAX - fd_slack) {
            continue;
        }
        int fd_capacity = fd_bytes + fd_slack;
        struct proc_fdinfo *fds = malloc((size_t)fd_capacity);
        if (fds == NULL) {
            result = -1;
            break;
        }
        fd_bytes = proc_pidinfo(pids[p], PROC_PIDLISTFDS, 0, fds, fd_capacity);
        for (size_t f = 0; fd_bytes > 0 && f < (size_t)fd_bytes / sizeof(*fds); f++) {
            if (fds[f].proc_fdtype != PROX_FDTYPE_VNODE) {
                continue;
            }
            struct vnode_fdinfo info = {0};
            int read = proc_pidfdinfo(pids[p], fds[f].proc_fd,
                                     PROC_PIDFDVNODEINFO, &info, sizeof(info));
            if (read != (int)sizeof(info) || !(info.pfi.fi_openflags & FWRITE)
                || !S_ISREG(info.pvi.vi_stat.vst_mode)) {
                continue;
            }
            const struct arkex_write_target key = {
                info.pvi.vi_stat.vst_dev, info.pvi.vi_stat.vst_ino
            };
            const struct arkex_write_target *found = bsearch(
                &key, targets, count, sizeof(*targets), compare_target);
            if (found != NULL) {
                result = (int)(found - targets) + 1;
                break;
            }
        }
        free(fds);
        if (result != 0) {
            break;
        }
    }
    free(pids);
    return result;
}

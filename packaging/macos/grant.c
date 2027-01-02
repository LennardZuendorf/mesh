#include "grant.h"
#include <libproc.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/uio.h>
#include <unistd.h>

int mesh_send_directory(int socket_fd, int directory_fd) {
    char approved = 0;
    struct iovec payload = { .iov_base = &approved, .iov_len = sizeof(approved) };
    union {
        struct cmsghdr alignment;
        unsigned char bytes[CMSG_SPACE(sizeof(directory_fd))];
    } control = { 0 };
    struct msghdr message = {
        .msg_iov = &payload,
        .msg_iovlen = 1,
        .msg_control = control.bytes,
        .msg_controllen = sizeof(control.bytes),
    };
    struct cmsghdr *header = CMSG_FIRSTHDR(&message);
    header->cmsg_len = CMSG_LEN(sizeof(directory_fd));
    header->cmsg_level = SOL_SOCKET;
    header->cmsg_type = SCM_RIGHTS;
    memcpy(CMSG_DATA(header), &directory_fd, sizeof(directory_fd));
    int no_signal = 1;
    if (setsockopt(socket_fd, SOL_SOCKET, SO_NOSIGPIPE, &no_signal, sizeof(no_signal)) != 0) {
        return -1;
    }
    return sendmsg(socket_fd, &message, 0) == 1 ? 0 : -1;
}

int csops(pid_t, unsigned int, void *, size_t);

int mesh_parent_matches(const char *executable, const char *cdhash) {
    const unsigned int code_directory_hash = 5;
    pid_t parent = getppid();
    char path[PROC_PIDPATHINFO_MAXSIZE] = { 0 };
    unsigned char hash[20];
    if (proc_pidpath(parent, path, sizeof(path)) <= 0 ||
        strcmp(path, executable) != 0 ||
        csops(parent, code_directory_hash, hash, sizeof(hash)) != 0 ||
        parent != getppid()) {
        return 0;
    }
    char actual[sizeof(hash) * 2 + 1];
    for (size_t i = 0; i < sizeof(hash); ++i) {
        snprintf(actual + 2 * i, 3, "%02x", hash[i]);
    }
    return strcmp(actual, cdhash) == 0;
}

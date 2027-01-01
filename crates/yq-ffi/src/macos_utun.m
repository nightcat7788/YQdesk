// Only the one-shot helper opens utun. OpenGNB, its map and the UI stay unprivileged.
#include <fcntl.h>
#include <net/if.h>
#include <net/if_utun.h>
#include <string.h>
#include <sys/kern_control.h>
#include <sys/socket.h>
#include <sys/sys_domain.h>
#include <sys/uio.h>
#include <sys/un.h>
#include <unistd.h>

static int transfer_fd(int stream, int fd) {
    char byte = 'U';
    struct iovec io = { &byte, 1 };
    union { struct cmsghdr align; char data[CMSG_SPACE(sizeof(int))]; } buf = {0};
    struct msghdr msg = { .msg_iov = &io, .msg_iovlen = 1,
                          .msg_control = buf.data, .msg_controllen = sizeof(buf.data) };
    struct cmsghdr *c = CMSG_FIRSTHDR(&msg);
    if (fd >= 0) {
        c->cmsg_level = SOL_SOCKET;
        c->cmsg_type = SCM_RIGHTS;
        c->cmsg_len = CMSG_LEN(sizeof(fd));
        memcpy(CMSG_DATA(c), &fd, sizeof(fd));
        return sendmsg(stream, &msg, 0) == 1 ? 0 : -1;
    }
    if (recvmsg(stream, &msg, 0) != 1 || (msg.msg_flags & MSG_CTRUNC)) return -1;
    // A verified helper can report a setup stage instead of sending a descriptor.
    if (!CMSG_FIRSTHDR(&msg)) return byte >= 3 && byte <= 5 ? -byte : -1;
    if (c->cmsg_level != SOL_SOCKET || c->cmsg_type != SCM_RIGHTS ||
        c->cmsg_len != CMSG_LEN(sizeof(fd))) return -1;
    memcpy(&fd, CMSG_DATA(c), sizeof(fd));
    if (byte != 'U' || fcntl(fd, F_SETFD, FD_CLOEXEC) < 0) {
        close(fd);
        return -1;
    }
    return fd;
}

#ifndef YQ_UTUN_HELPER
int yq_receive_utun(int stream, char *name, socklen_t capacity) {
    uid_t uid;
    gid_t gid;
    if (getpeereid(stream, &uid, &gid) || uid != 0) return -1;
    int fd = transfer_fd(stream, -1);
    if (fd >= 0 && getsockopt(fd, SYSPROTO_CONTROL, UTUN_OPT_IFNAME, name, &capacity)) {
        close(fd);
        return -1;
    }
    return fd;
}
#else
#include <arpa/inet.h>
#include <stdlib.h>
#include <sys/ioctl.h>
#include <sys/wait.h>

static int setup_failed(int stream, char stage) {
    (void)write(stream, &stage, 1);
    return stage;
}

static int run(char *const args[]) {
    pid_t pid = fork();
    if (!pid) {
        execv(args[0], args);
        _exit(127);
    }
    int status;
    return pid > 0 && waitpid(pid, &status, 0) == pid &&
           WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

int main(int argc, char **argv) {
    struct in_addr ip;
    if (argc != 4 || geteuid() != 0 || inet_pton(AF_INET, argv[2], &ip) != 1) return 1;
    unsigned addr = ntohl(ip.s_addr);
    if ((addr >> 16) != (10 * 256 + 199) || ((addr >> 8) & 255) > 1 || !(addr & 255) || (addr & 255) > 250) return 1;
    struct sockaddr_un un = { .sun_family = AF_UNIX, .sun_len = sizeof(un) };
    if (strlcpy(un.sun_path, argv[1], sizeof(un.sun_path)) >= sizeof(un.sun_path)) return 1;
    int stream = socket(AF_UNIX, SOCK_STREAM, 0);
    uid_t uid;
    gid_t gid;
    if (stream < 0 || connect(stream, (struct sockaddr *)&un, sizeof(un)) ||
        getpeereid(stream, &uid, &gid) || uid != strtoul(argv[3], NULL, 10) ||
        fcntl(stream, F_SETFD, FD_CLOEXEC) < 0) return 2;

    struct ctl_info info = { .ctl_name = UTUN_CONTROL_NAME };
    int fd = socket(PF_SYSTEM, SOCK_DGRAM, SYSPROTO_CONTROL);
    if (fd < 0 || fcntl(fd, F_SETFD, FD_CLOEXEC) < 0 || ioctl(fd, CTLIOCGINFO, &info))
        return setup_failed(stream, 3);
    struct sockaddr_ctl sc = { .sc_len = sizeof(sc), .sc_family = AF_SYSTEM,
                               .ss_sysaddr = AF_SYS_CONTROL, .sc_id = info.ctl_id };
    char name[IFNAMSIZ] = {0};
    socklen_t len = sizeof(name);
    if (connect(fd, (struct sockaddr *)&sc, sizeof(sc)) ||
        getsockopt(fd, SYSPROTO_CONTROL, UTUN_OPT_IFNAME, name, &len)) return setup_failed(stream, 3);

    // Route only this lease pool. Never replace a route owned by another VPN.
    char *network = (addr & 256) ? "10.199.1.0" : "10.199.0.0";
    if (!run((char *[]){"/sbin/ifconfig", name, "inet", argv[2], argv[2], "netmask",
                        "255.255.255.255", "mtu", "1280", "up", NULL})) return setup_failed(stream, 4);
    if (!run((char *[]){"/sbin/route", "-n", "add", "-net", network, "-netmask",
                        "255.255.255.0", "-interface", name, NULL})) return setup_failed(stream, 5);
    struct timeval timeout = { .tv_sec = 5 };
    char ack;
    if (setsockopt(stream, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout)) ||
        transfer_fd(stream, fd) || read(stream, &ack, 1) != 1 || ack != 'K') return 6;
    return 0;
}
#endif

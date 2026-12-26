// Test fuer Unix-Sockets: socketpair, benannte Sockets (bind/listen/accept/connect),
// poll und das Weitergeben von Dateien (SCM_RIGHTS) - so reden Wayland-Programme.
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <poll.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>
static int send_fd(int s, int fd, const char *msg) {
    char cbuf[CMSG_SPACE(sizeof(int))]; memset(cbuf, 0, sizeof cbuf);
    struct iovec io = { (void*)msg, strlen(msg) };
    struct msghdr m = {0}; m.msg_iov = &io; m.msg_iovlen = 1; m.msg_control = cbuf; m.msg_controllen = sizeof cbuf;
    struct cmsghdr *c = CMSG_FIRSTHDR(&m); c->cmsg_level = SOL_SOCKET; c->cmsg_type = SCM_RIGHTS; c->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(c), &fd, sizeof(int));
    return sendmsg(s, &m, 0);
}
static int recv_fd(int s, char *buf, int n) {
    char cbuf[CMSG_SPACE(sizeof(int))];
    struct iovec io = { buf, n };
    struct msghdr m = {0}; m.msg_iov = &io; m.msg_iovlen = 1; m.msg_control = cbuf; m.msg_controllen = sizeof cbuf;
    int r = recvmsg(s, &m, 0); if (r < 0) return -1; buf[r] = 0;
    struct cmsghdr *c = CMSG_FIRSTHDR(&m);
    if (!c || c->cmsg_type != SCM_RIGHTS) return -2;
    int fd; memcpy(&fd, CMSG_DATA(c), sizeof(int)); return fd;
}
int main(void) {
    int ok = 1;
    // 1) socketpair + fork
    int sv[2]; socketpair(AF_UNIX, SOCK_STREAM, 0, sv);
    if (fork() == 0) { close(sv[0]); char b[64]; int n = read(sv[1], b, 63); b[n > 0 ? n : 0] = 0; write(sv[1], "pong", 4); _exit(strcmp(b, "ping") != 0); }
    close(sv[1]); write(sv[0], "ping", 4); char b[16] = {0}; read(sv[0], b, 15);
    int st; wait(&st);
    printf("1) socketpair:        %s (%s)\n", strcmp(b, "pong") == 0 && WEXITSTATUS(st) == 0 ? "ok" : "FEHLER", b);
    ok &= strcmp(b, "pong") == 0;
    // 2) benannter Socket + Datei weitergeben
    int srv = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    struct sockaddr_un a = { .sun_family = AF_UNIX }; strcpy(a.sun_path, "/tmp/wayland-test");
    if (bind(srv, (void*)&a, sizeof a) || listen(srv, 4)) { printf("bind/listen FEHLER\n"); return 1; }
    if (fork() == 0) {
        int c = socket(AF_UNIX, SOCK_STREAM, 0);
        if (connect(c, (void*)&a, sizeof a)) _exit(2);
        int p[2]; pipe(p); write(p[1], "geheim", 6); close(p[1]);
        send_fd(c, p[0], "hier ist eine Datei");
        char r[8]; read(c, r, 8); _exit(0);
    }
    struct pollfd pf = { srv, POLLIN, 0 };
    int pr = poll(&pf, 1, 5000);
    int c = accept(srv, 0, 0);
    char msg[64]; int fd = recv_fd(c, msg, 63);
    char data[16] = {0}; if (fd >= 0) read(fd, data, 15);
    write(c, "danke", 5); wait(&st);
    printf("2) bind/accept/poll:  %s (poll=%d)\n", c >= 0 && pr == 1 ? "ok" : "FEHLER", pr);
    printf("3) Datei weitergeben: %s (Nachricht '%s', Inhalt '%s')\n", strcmp(data, "geheim") == 0 ? "ok" : "FEHLER", msg, data);
    ok &= c >= 0 && strcmp(data, "geheim") == 0;
    printf(ok ? "Alles richtig.\n" : "Es gab Fehler.\n");
    return !ok;
}

// Test fuer geteilten Speicher: memfd_create + mmap(MAP_SHARED), ueber fork und ueber
// einen Unix-Socket weitergegeben (genau so tauschen Wayland-Programme Bildpuffer aus).
#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/wait.h>
static void send_fd(int s, int fd) {
    char c[CMSG_SPACE(sizeof(int))] = {0}; char b = 'x';
    struct iovec io = { &b, 1 }; struct msghdr m = {0};
    m.msg_iov = &io; m.msg_iovlen = 1; m.msg_control = c; m.msg_controllen = sizeof c;
    struct cmsghdr *h = CMSG_FIRSTHDR(&m); h->cmsg_level = SOL_SOCKET; h->cmsg_type = SCM_RIGHTS; h->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(h), &fd, sizeof fd); sendmsg(s, &m, 0);
}
static int recv_fd(int s) {
    char c[CMSG_SPACE(sizeof(int))]; char b; struct iovec io = { &b, 1 }; struct msghdr m = {0};
    m.msg_iov = &io; m.msg_iovlen = 1; m.msg_control = c; m.msg_controllen = sizeof c;
    if (recvmsg(s, &m, 0) <= 0) return -1;
    struct cmsghdr *h = CMSG_FIRSTHDR(&m); int fd = -1; if (h) memcpy(&fd, CMSG_DATA(h), sizeof fd); return fd;
}
int main(void) {
    int ok = 1;
    // 1) memfd + fork: Kind schreibt, Eltern sehen es
    int fd = memfd_create("puffer", MFD_CLOEXEC);
    ftruncate(fd, 64 * 1024);
    unsigned *p = mmap(0, 64 * 1024, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (fork() == 0) { for (int i = 0; i < 16384; i++) p[i] = i * 3; _exit(0); }
    wait(0);
    int good = 1; for (int i = 0; i < 16384; i++) if (p[i] != (unsigned)i * 3) { good = 0; break; }
    printf("1) memfd + fork:         %s\n", good ? "ok" : "FEHLER"); ok &= good;
    // 2) memfd ueber Unix-Socket an anderen Prozess, beide Richtungen
    int sv[2]; socketpair(AF_UNIX, SOCK_STREAM, 0, sv);
    if (fork() == 0) {
        int m = memfd_create("bild", 0); ftruncate(m, 4096 * 4);
        char *q = mmap(0, 4096 * 4, PROT_READ | PROT_WRITE, MAP_SHARED, m, 0);
        strcpy(q, "Bild vom Programm"); send_fd(sv[1], m);
        char b; read(sv[1], &b, 1);          // warten, bis die Eltern geantwortet haben
        _exit(strcmp(q + 8192, "Antwort vom Fenstermanager") != 0);
    }
    int r = recv_fd(sv[0]);
    char *q = mmap(0, 4096 * 4, PROT_READ | PROT_WRITE, MAP_SHARED, r, 0);
    int g1 = q != MAP_FAILED && strcmp(q, "Bild vom Programm") == 0;
    if (g1) strcpy(q + 8192, "Antwort vom Fenstermanager");
    write(sv[0], "k", 1);
    int st; wait(&st);
    int g2 = WIFEXITED(st) && WEXITSTATUS(st) == 0;
    printf("2) Puffer weitergeben:   %s ('%s')\n", g1 ? "ok" : "FEHLER", g1 ? q : "-");
    printf("3) zurueckschreiben:     %s\n", g2 ? "ok" : "FEHLER");
    ok &= g1 && g2;
    printf(ok ? "Alles richtig.\n" : "Es gab Fehler.\n");
    return !ok;
}

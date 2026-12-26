// Prueft, was grosse Programme (Browser, Datenbanken) von Dateien, Speicher und Prozessen erwarten
#define _GNU_SOURCE
#include <errno.h>
#include <sys/file.h>
#include <sys/wait.h>
#include <fcntl.h>
#include <pthread.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>
extern char **environ;
static int fehler;
static void pruefe(int ok, const char *was) { printf("%s %s\n", ok ? "[OK]    " : "[FEHLER]", was); fflush(stdout); if (!ok) fehler++; }
#define F "/tmp/ofentest.db"

static void sende(int s, const char *d, int n, int fd) {
    char cb[64] = ""; struct iovec io = { (void *)d, n }; struct msghdr m = { .msg_iov = &io, .msg_iovlen = 1 };
    if (fd >= 0) {
        m.msg_control = cb; m.msg_controllen = CMSG_SPACE(sizeof(int));
        struct cmsghdr *c = CMSG_FIRSTHDR(&m); c->cmsg_level = SOL_SOCKET; c->cmsg_type = SCM_RIGHTS; c->cmsg_len = CMSG_LEN(sizeof(int));
        memcpy(CMSG_DATA(c), &fd, sizeof fd);
    }
    sendmsg(s, &m, 0);
}
static int hole(int s, char *buf, int max, int *fd) {
    char cb[64]; struct iovec io = { buf, max }; struct msghdr m = { .msg_iov = &io, .msg_iovlen = 1, .msg_control = cb, .msg_controllen = sizeof cb };
    int n = recvmsg(s, &m, 0); struct cmsghdr *c = CMSG_FIRSTHDR(&m); *fd = -1;
    if (c && c->cmsg_type == SCM_RIGHTS) memcpy(fd, CMSG_DATA(c), sizeof *fd);
    return n;
}

int main(void) {
    struct stat st; char b[64] = ""; int x;
    unlink(F);
    int a = open(F, O_RDWR | O_CREAT, 0644);
    pruefe(a >= 0 && !stat(F, &st) && st.st_size == 0, "neue Datei ist sofort da");
    int c = open(F, O_RDWR);
    write(a, "hallo", 5); pread(c, b, 5, 0);
    pwrite(c, "H", 1, 0); pwrite(c, "!", 1, 5);
    char d[16] = ""; pread(a, d, 6, 0); stat(F, &st);
    pruefe(!strcmp(b, "hallo") && !strcmp(d, "Hallo!") && st.st_size == 6, "zweimal geoeffnet: gleicher Inhalt");
    rename(F, F "2"); pwrite(a, "h", 1, 0); close(a);
    x = open(F "2", O_RDONLY); memset(d, 0, sizeof d); read(x, d, 15); close(x);
    pruefe(stat(F, &st) == -1 && !strcmp(d, "hallo!"), "umbenannt waehrend offen");
    unlink(F "2"); write(c, "weg", 3); close(c);
    pruefe(stat(F "2", &st) == -1, "geloeschte Datei bleibt geloescht");

    // posix_spawn / vfork
    pid_t p; char *av[] = { "/bin/sh", "-c", "exit 7", 0 };
    int r = posix_spawn(&p, "/bin/sh", 0, 0, av, environ); waitpid(p, &x, 0);
    pruefe(r == 0 && WEXITSTATUS(x) == 7, "posix_spawn");
    r = posix_spawn(&p, "/gibt/es/nicht", 0, 0, av, environ);
    pruefe(r == ENOENT, "posix_spawn meldet Fehler");
    volatile int geteilt = 0;
    p = vfork(); if (!p) { geteilt = 5; _exit(3); }
    waitpid(p, &x, 0);
    pruefe(geteilt == 5 && WEXITSTATUS(x) == 3, "vfork teilt den Speicher");
    char *gross = malloc(200 << 20); memset(gross, 1, 200 << 20);
    int gut = 1; for (int i = 0; i < 20; i++) { posix_spawn(&p, "/bin/true", 0, 0, av, environ); waitpid(p, &x, 0); if (x) gut = 0; }
    pruefe(gut && gross[199 << 20] == 1, "20 Programme aus einem 200-MiB-Prozess gestartet");

    // Speicher
    size_t G = 1ul << 34; char *m = mmap(0, G, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    int ok = m != MAP_FAILED && !mprotect(m + G / 2, 1 << 20, PROT_READ | PROT_WRITE);
    if (ok) { m[G / 2 + 5] = 9; ok = m[G / 2 + 5] == 9 && m[G / 2 + 4096] == 0; }
    pruefe(ok && !munmap(m, G), "16 GiB reservieren, Teil benutzen");
    memset(gross, 7, 8192); char *q = (char *)(((long)gross + 4095) & ~4095l);
    madvise(q, 4096, MADV_DONTNEED); pruefe(q[0] == 0 && q[4095] == 0 && gross[1 << 20] == 1, "MADV_DONTNEED leert");
    pthread_attr_t at; void *sa; size_t sg; r = pthread_getattr_np(pthread_self(), &at); pthread_attr_getstack(&at, &sa, &sg);
    pruefe(r == 0 && (char *)&at > (char *)sa && (char *)&at < (char *)sa + sg && sg >= 4 << 20, "Stapel des Haupt-Threads");

    // Dateien im Socket kommen genau mit ihren Bytes
    int s[2], f1, f2, f3; socketpair(AF_UNIX, SOCK_STREAM, 0, s);
    sende(s[0], "AA", 2, 0); sende(s[0], "BBB", 3, 1); sende(s[0], "C", 1, -1); sende(s[0], "D", 1, 2);
    int n1 = hole(s[1], b, 60, &f1), n2 = hole(s[1], b, 60, &f2), rest = n1 + n2;
    pruefe(n1 == 2 && f1 >= 0 && n2 >= 3 && f2 >= 0, "Dateien im Datenstrom an der richtigen Stelle");
    f3 = -1; while (rest < 7) { int k; rest += hole(s[1], b, 60, &k); if (k >= 0) f3 = k; }
    pruefe(rest == 7 && f3 >= 0, "alle Dateien angekommen");

    // Nachrichten-Sockets: Grenzen bleiben erhalten, Rest einer zu langen Nachricht verfaellt
    int m2[2]; socketpair(AF_UNIX, SOCK_SEQPACKET, 0, m2);
    write(m2[0], "eins", 4); write(m2[0], "zweizwei", 8); write(m2[0], "drei", 4);
    memset(b, 0, 64); n1 = read(m2[1], b, 60); n2 = recv(m2[1], b + 10, 4, 0); int n3 = read(m2[1], b + 20, 60 - 20);
    int sb = 0, ty = 0; socklen_t sl = 4; getsockopt(m2[0], SOL_SOCKET, SO_SNDBUF, &sb, &sl); getsockopt(m2[0], SOL_SOCKET, SO_TYPE, &ty, &sl);
    pruefe(n1 == 4 && n2 == 4 && n3 == 4 && !strcmp(b + 20, "drei") && sb > 4096 && ty == SOCK_SEQPACKET, "Nachrichten bleiben getrennt");
    shutdown(m2[0], SHUT_WR); pruefe(read(m2[1], b, 9) == 0 && write(m2[1], "x", 1) == 1 && read(m2[0], b, 9) == 1, "shutdown einer Richtung");
    // epoll: flankengesteuert nur Neues melden, ONESHOT nur einmal
    int ep = epoll_create1(0), ev = eventfd(0, EFD_NONBLOCK), pp[2]; pipe(pp); struct epoll_event e = { .events = EPOLLIN | EPOLLET }, g[4]; long eins = 1;
    epoll_ctl(ep, EPOLL_CTL_ADD, ev, &e); epoll_ctl(ep, EPOLL_CTL_ADD, pp[0], &e);
    write(ev, &eins, 8); n1 = epoll_wait(ep, g, 4, 1000); n2 = epoll_wait(ep, g, 4, 20); write(ev, &eins, 8); n3 = epoll_wait(ep, g, 4, 1000);
    write(pp[1], "a", 1); int n4 = epoll_wait(ep, g, 4, 1000), n5 = epoll_wait(ep, g, 4, 20); write(pp[1], "b", 1); int n6 = epoll_wait(ep, g, 4, 1000);
    pruefe(n1 == 1 && n2 == 0 && n3 == 1 && n4 == 1 && n5 == 0 && n6 == 1, "epoll EPOLLET meldet nur Neues");
    e.events = EPOLLIN | EPOLLONESHOT; epoll_ctl(ep, EPOLL_CTL_MOD, ev, &e); n1 = epoll_wait(ep, g, 4, 1000); n2 = epoll_wait(ep, g, 4, 20);
    epoll_ctl(ep, EPOLL_CTL_MOD, ev, &e); n3 = epoll_wait(ep, g, 4, 1000); pruefe(n1 == 1 && n2 == 0 && n3 == 1, "epoll EPOLLONESHOT");
    close(ev); ev = eventfd(1, 0); e.events = EPOLLIN; pruefe(epoll_ctl(ep, EPOLL_CTL_ADD, ev, &e) == 0 && epoll_wait(ep, g, 4, 1000) == 1, "epoll vergisst geschlossene Dateien");
    int np[2]; pipe2(np, O_NONBLOCK); pruefe(read(np[0], b, 1) == -1 && errno == EAGAIN, "Pipe ohne Warten");

    // geteilter Speicher nur zum Lesen weiter oeffnen
    int mf = memfd_create("t", 0); ftruncate(mf, 8192); char *w = mmap(0, 8192, 3, MAP_SHARED, mf, 0); char pf[40];
    sprintf(pf, "/proc/self/fd/%d", mf); int ro = open(pf, O_RDONLY); char *l = mmap(0, 8192, PROT_READ, MAP_SHARED, ro, 0);
    ok = ro >= 0 && l != MAP_FAILED; if (ok) { w[5000] = 42; ok = l[5000] == 42; }
    pruefe(ok, "memfd ueber /proc/self/fd oeffnen");

    // umbenennen: vorhandene Datei ersetzen, Ziel in einem offenen Ordner, NOREPLACE, Ordner mit offener Datei
    int u = open(F "a", O_CREAT | O_RDWR | O_TRUNC, 0644), q2 = open(F "b", O_CREAT | O_RDWR | O_TRUNC, 0644); write(u, "neu", 3); write(q2, "alt", 3); close(q2);
    ok = rename(F "a", F "b") == 0; close(u); u = open(F "b", O_RDONLY); memset(b, 0, 9); read(u, b, 9); close(u);
    pruefe(ok && !strcmp(b, "neu") && access(F "a", F_OK) != 0, "umbenennen ersetzt die alte Datei");
    mkdir("/tmp/od", 0755); int od = open("/tmp/od", O_RDONLY | O_DIRECTORY); u = open(F "a", O_CREAT | O_RDWR, 0644); close(u);
    n1 = syscall(316, AT_FDCWD, F "a", AT_FDCWD, F "b", 1); n2 = errno; n3 = renameat(AT_FDCWD, F "b", od, "ziel");
    pruefe(n1 == -1 && n2 == EEXIST && n3 == 0 && access("/tmp/od/ziel", F_OK) == 0 && faccessat(od, "ziel", F_OK, 0) == 0, "renameat in einen offenen Ordner");
    u = open("/tmp/od/ziel", O_RDWR); n1 = rename("/tmp/od", "/tmp/oe"); pwrite(u, "N", 1, 0); close(u); u = open("/tmp/oe/ziel", O_RDONLY); memset(b, 0, 9); read(u, b, 9); close(u);
    n2 = rename("/tmp/oe", "/tmp/oe/x"); n3 = errno; mkdir("/tmp/of", 0755); u = open("/tmp/of/x", O_CREAT | O_RDWR, 0644); close(u); n4 = rename("/tmp/oe", "/tmp/of"); n5 = errno;
    pruefe(n1 == 0 && !strcmp(b, "Neu") && access("/tmp/od", F_OK) != 0 && n2 == -1 && n3 == EINVAL && n4 == -1 && n5 == ENOTEMPTY, "Ordner mit offener Datei umbenennen");
    close(od); unlink("/tmp/oe/ziel"); unlink("/tmp/of/x"); rmdir("/tmp/oe"); rmdir("/tmp/of"); unlink(F "a");

    // Dateisperren (SQLite) zwischen Prozessen, waitid
    u = open(F "s", O_CREAT | O_RDWR | O_TRUNC, 0644); write(u, "0123456789", 10); struct flock l1 = { .l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = 2, .l_len = 4 }, l2;
    l2 = l1; n1 = fcntl(u, F_GETLK, &l2); n2 = l2.l_type; n3 = fcntl(u, F_SETLK, &l1); int bereit[2]; pipe(bereit); int vater = getpid();
    pid_t kd = fork();
    if (!kd) {
        int v = open(F "s", O_RDWR), g = 0; struct flock k = { .l_type = F_RDLCK, .l_whence = SEEK_SET, .l_start = 0, .l_len = 0 };
        g |= fcntl(v, F_GETLK, &k) != 0 || k.l_type != F_WRLCK || k.l_start != 2 || k.l_len != 4 || k.l_pid != vater;
        k = (struct flock){ .l_type = F_WRLCK, .l_start = 2, .l_len = 1 }; g |= (fcntl(v, F_SETLK, &k) != -1 || errno != EAGAIN) << 1;
        k = (struct flock){ .l_type = F_WRLCK, .l_start = 6, .l_len = 2 }; g |= (fcntl(v, F_SETLK, &k) != 0) << 2;
        g |= (flock(v, LOCK_EX | LOCK_NB) != 0) << 3; // unabhaengig von fcntl
        write(bereit[1], "x", 1); k = (struct flock){ .l_type = F_WRLCK, .l_start = 2, .l_len = 1 }; g |= (fcntl(v, F_SETLKW, &k) != 0) << 4;
        _exit(g);
    }
    read(bereit[0], b, 1); n4 = flock(u, LOCK_EX | LOCK_NB); n5 = errno; usleep(20000); siginfo_t si; memset(&si, 0, sizeof si);
    n6 = waitid(P_PID, kd, &si, WEXITED | WNOHANG); int leer = si.si_pid; l1.l_type = F_UNLCK; fcntl(u, F_SETLK, &l1);
    int w1 = waitid(P_PID, kd, &si, WEXITED | WNOWAIT), c1 = si.si_status, w2 = waitid(P_ALL, 0, &si, WEXITED), w3 = waitid(P_PID, kd, 0, WEXITED), e3 = errno;
    pruefe(n1 == 0 && n2 == F_UNLCK && n3 == 0 && n4 == -1 && n5 == EWOULDBLOCK && c1 == 0 && flock(u, LOCK_EX | LOCK_NB) == 0, "Dateisperren zwischen Prozessen");
    pruefe(n6 == 0 && leer == 0 && w1 == 0 && w2 == 0 && si.si_pid == kd && si.si_code == CLD_EXITED && w3 == -1 && e3 == ECHILD, "waitid");
    close(u); unlink(F "s");
    u = open("/dev/urandom", O_RDONLY); char z1[32] = {0}, z2[32] = {0}; n1 = read(u, z1, 32); n2 = read(u, z2, 32); close(u);
    u = open("/dev/zero", O_RDONLY); char z3[32]; memset(z3, 1, 32); n3 = read(u, z3, 32); close(u); static char nul[32];
    pruefe(n1 == 32 && n2 == 32 && memcmp(z1, z2, 32) && memcmp(z1, nul, 32) && n3 == 32 && !memcmp(z3, nul, 32), "/dev/urandom und /dev/zero");
    puts(fehler ? "FEHLER gefunden" : "Alles in Ordnung");
    return fehler != 0;
}

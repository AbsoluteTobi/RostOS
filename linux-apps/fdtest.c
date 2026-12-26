// Prueft Dateinummern: O_CLOEXEC in allen Varianten, close_range, dup2 mit geaenderter Datei
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static int fehler;
static void pruefe(int ok, const char *was) { printf("%s %s\n", ok ? "[OK]    " : "[FEHLER]", was); fflush(stdout); if (!ok) fehler++; }

int main(int argc, char **argv) {
    if (argc > 1) { // nach exec: Argument = Nummern, die zu bzw. offen sein sollen
        for (int i = 1; i < argc; i++) {
            int fd = atoi(argv[i] + 1), offen = fcntl(fd, F_GETFD) >= 0;
            if (offen != (argv[i][0] == 'o')) { printf("         Nummer %d ist %s\n", fd, offen ? "offen" : "zu"); fflush(stdout); return 1; }
        }
        return 0;
    }
    int p[2], sp[2], q[2], st;
    pipe2(p, O_CLOEXEC); pipe(q);
    socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, sp);
    int zu[] = { p[0], p[1], sp[0], sp[1], open("/etc/passwd", O_RDONLY | O_CLOEXEC), memfd_create("x", MFD_CLOEXEC),
                 eventfd(0, EFD_CLOEXEC), epoll_create1(EPOLL_CLOEXEC), fcntl(q[0], F_DUPFD_CLOEXEC, 30), dup3(q[1], 40, O_CLOEXEC), dup(q[0]) };
    int n = sizeof zu / sizeof *zu;
    fcntl(zu[n - 1], F_SETFD, FD_CLOEXEC);
    int alle = 1;
    for (int i = 0; i < n; i++) if (zu[i] >= 0 && fcntl(zu[i], F_GETFD) != FD_CLOEXEC) { printf("         Eintrag %d\n", i); alle = 0; }
    pruefe(alle, "O_CLOEXEC wird gemerkt");
    pruefe(fcntl(q[0], F_GETFD) == 0 && fcntl(99, F_GETFD) == -1, "F_GETFD sonst");
    if (!fork()) {
        char *a[32] = { argv[0] }; char b[32][8]; int k = 1;
        for (int i = 0; i < n; i++) if (zu[i] >= 0) { sprintf(b[k], "z%d", zu[i]); a[k] = b[k]; k++; }
        sprintf(b[k], "o%d", q[0]); a[k] = b[k]; k++;
        sprintf(b[k], "o%d", q[1]); a[k] = b[k]; k++;
        execv("/proc/self/exe", a); _exit(9);
    }
    wait(&st);
    pruefe(WIFEXITED(st) && WEXITSTATUS(st) == 0, "exec schliesst genau diese");

    // Dateinummer ueber Socket: MSG_CMSG_CLOEXEC
    char d = 'x', cb[64]; struct iovec io = { &d, 1 };
    struct msghdr m = { .msg_iov = &io, .msg_iovlen = 1, .msg_control = cb, .msg_controllen = CMSG_SPACE(sizeof(int)) };
    memset(cb, 0, sizeof cb);
    struct cmsghdr *c = CMSG_FIRSTHDR(&m); c->cmsg_level = SOL_SOCKET; c->cmsg_type = SCM_RIGHTS; c->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(c), &q[0], sizeof(int));
    sendmsg(sp[0], &m, 0); m.msg_controllen = sizeof cb;
    recvmsg(sp[1], &m, MSG_CMSG_CLOEXEC);
    int neu; memcpy(&neu, CMSG_DATA(CMSG_FIRSTHDR(&m)), sizeof neu);
    pruefe(fcntl(neu, F_GETFD) == FD_CLOEXEC, "empfangene Datei mit MSG_CMSG_CLOEXEC");

    // dup2 ersetzt eine geaenderte Datei: Inhalt muss gespeichert sein
    int f = open("/tmp/fdtest.txt", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    write(f, "gesichert", 9); dup2(q[0], f);
    char buf[16] = ""; int g = open("/tmp/fdtest.txt", O_RDONLY); read(g, buf, 15); close(g); close(f);
    pruefe(!strcmp(buf, "gesichert"), "dup2 sichert die ersetzte Datei");
    f = open("/tmp/fdtest.txt", O_WRONLY | O_TRUNC); write(f, "zwei", 4);
    pruefe(syscall(436, 3, ~0u, 0) == 0 && fcntl(q[0], F_GETFD) == -1 && fcntl(1, F_GETFD) == 0, "close_range");
    memset(buf, 0, sizeof buf); g = open("/tmp/fdtest.txt", O_RDONLY); read(g, buf, 15); close(g); unlink("/tmp/fdtest.txt");
    pruefe(g == 3 && !strcmp(buf, "zwei"), "close_range sichert Dateien");
    puts(fehler ? "FEHLER gefunden" : "Alles in Ordnung");
    return fehler != 0;
}

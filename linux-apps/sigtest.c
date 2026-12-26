// Prueft Signal-Feinheiten: Maske, sigsuspend, ppoll-Maske, SIGCHLD, SA_RESTART
#define _GNU_SOURCE
#include <errno.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static int fehler;
static volatile sig_atomic_t anz[65];
static void h(int s) { anz[s]++; }
static void pruefe(int ok, const char *was) { printf("%s %s\n", ok ? "[OK]    " : "[FEHLER]", was); fflush(stdout); if (!ok) fehler++; }
static void setze(int s, int flags) { struct sigaction a; memset(&a, 0, sizeof a); a.sa_handler = h; a.sa_flags = flags; sigaction(s, &a, 0); }
static pid_t kind(int ms, int sig) {
    pid_t p = fork();
    if (!p) { usleep(ms * 1000); if (sig) kill(getppid(), sig); usleep(20000); _exit(3); }
    return p;
}

int main(void) {
    sigset_t m, alt, off;
    int p[2], st, n;
    char c;
    setze(SIGUSR1, 0); setze(SIGUSR2, 0); setze(SIGCHLD, SA_RESTART);

    // 1) gesperrtes Signal bleibt liegen, das Nachbar-Signal nicht
    sigemptyset(&m); sigaddset(&m, SIGUSR1);
    sigprocmask(SIG_BLOCK, &m, &alt);
    raise(SIGUSR1); raise(SIGUSR2);
    sigpending(&off);
    pruefe(anz[SIGUSR1] == 0 && anz[SIGUSR2] == 1 && sigismember(&off, SIGUSR1) == 1, "gesperrtes Signal wartet, andere kommen an");

    // 2) sigsuspend stellt es zu und setzt die Maske danach zurueck
    sigset_t leer; sigemptyset(&leer);
    n = sigsuspend(&leer);
    sigset_t jetzt; sigprocmask(SIG_SETMASK, 0, &jetzt);
    pruefe(n == -1 && errno == EINTR && anz[SIGUSR1] == 1 && sigismember(&jetzt, SIGUSR1) == 1, "sigsuspend mit wartendem Signal");

    // 3) Signal kommt erst waehrend sigsuspend
    pid_t k = kind(100, SIGUSR1);
    while (anz[SIGUSR1] < 2) sigsuspend(&leer);
    pruefe(anz[SIGUSR1] == 2, "sigsuspend wartet auf ein Signal");
    waitpid(k, &st, 0);

    // 4) ppoll: gesperrtes Signal bricht nur mit passender Maske ab
    pipe(p);
    struct pollfd pf = { p[0], POLLIN, 0 };
    k = kind(50, SIGUSR1);
    n = poll(&pf, 1, 300);
    // SIGCHLD des Kindes darf poll abbrechen, SIGUSR1 aber nicht zugestellt sein
    pruefe(anz[SIGUSR1] == 2, "poll laesst gesperrtes Signal liegen");
    struct timespec t = { 5, 0 };
    n = ppoll(&pf, 1, &t, &leer);
    pruefe(n == -1 && errno == EINTR && anz[SIGUSR1] == 3, "ppoll mit eigener Maske");
    waitpid(k, &st, 0);
    sigprocmask(SIG_SETMASK, &alt, 0);

    // 5) read wird durch SIGCHLD (SA_RESTART) nicht abgebrochen
    int vor = anz[SIGCHLD];
    pid_t a = kind(50, 0), b = fork();
    if (!b) { usleep(300000); write(p[1], "x", 1); _exit(0); }
    n = read(p[0], &c, 1);
    pruefe(n == 1 && c == 'x' && anz[SIGCHLD] > vor, "read laeuft nach SIGCHLD weiter (SA_RESTART)");
    waitpid(a, &st, 0); pruefe(WIFEXITED(st) && WEXITSTATUS(st) == 3, "Ergebnis des Kindes");
    waitpid(b, &st, 0);

    // 6) ohne SA_RESTART: EINTR
    k = kind(50, SIGUSR2);
    n = read(p[0], &c, 1);
    pruefe(n == -1 && errno == EINTR, "read bricht ohne SA_RESTART ab");
    waitpid(k, &st, 0);

    // 7) viele Signale waehrend Daten durch eine Pipe laufen: nichts darf fehlen
    setze(SIGUSR1, SA_RESTART);
    pid_t eltern = getpid();
    a = fork();
    if (!a) { for (int i = 0; i < 300; i++) { kill(eltern, SIGUSR1); if (i % 8 == 0) usleep(1000); } _exit(0); }
    b = fork();
    if (!b) { for (int i = 0; i < 3000; i++) { c = i; write(p[1], &c, 1); if (i % 64 == 0) usleep(1000); } _exit(0); }
    int gut = 1;
    for (int i = 0; i < 3000 && gut; i++) if (read(p[0], &c, 1) != 1 || c != (char)i) gut = 0;
    pruefe(gut, "3000 Bytes trotz Signalflut vollstaendig");
    waitpid(a, &st, 0); waitpid(b, &st, 0);
    puts(fehler ? "FEHLER gefunden" : "Alles in Ordnung");
    return fehler != 0;
}

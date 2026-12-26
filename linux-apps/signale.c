// Test fuer die Linux-Schicht: Signal-Handler (sigaction), raise, kill zwischen Prozessen.
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <sys/wait.h>

static volatile int count = 0;
static void on_sig(int sig, siginfo_t *si, void *uc) {
    (void)uc;
    count++;
    printf("  Handler: Signal %d (%s) von Prozess %d\n", sig, strsignal(sig), si->si_pid);
}

int main(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = on_sig;
    sa.sa_flags = SA_SIGINFO;
    sigaction(SIGUSR1, &sa, NULL);
    sigaction(SIGUSR2, &sa, NULL);
    sigaction(SIGTERM, &sa, NULL);
    printf("Signale auf RostOS (pid %d)\n", getpid());
    raise(SIGUSR1);
    kill(getpid(), SIGTERM);
    pid_t c = fork();
    if (c == 0) {
        printf("  Kind %d schlaeft und wartet auf ein Signal ...\n", getpid());
        unsigned left = sleep(10);
        printf("  Kind: Schlaf unterbrochen (noch %u s), Handler lief %d mal\n", left, count);
        _exit(count == 3 ? 7 : 1); /* 2 geerbt vom Elternprozess + 1 eigenes */
    }
    sleep(1);
    kill(c, SIGUSR2);
    int st = 0;
    waitpid(c, &st, 0);
    printf("Kind beendet mit Code %d, eigene Handler: %d - %s\n", WEXITSTATUS(st), count,
           (count == 2 && WEXITSTATUS(st) == 7) ? "alles richtig" : "FEHLER");
    return 0;
}

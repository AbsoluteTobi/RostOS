// Test fuer die Linux-Schicht: echte POSIX-Threads (pthread) mit Mutex und Bedingungsvariable.
#include <pthread.h>
#include <stdio.h>
#include <unistd.h>
#include <sys/syscall.h>

#define N 4
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t done_cv = PTHREAD_COND_INITIALIZER;
static long total = 0;
static int finished = 0;

static int is_prime(long n) {
    if (n < 2) return 0;
    for (long d = 2; d * d <= n; d++) if (n % d == 0) return 0;
    return 1;
}

static void *work(void *arg) {
    long id = (long)arg, count = 0;
    for (long n = id; n < 200000; n += N) count += is_prime(n);
    pthread_mutex_lock(&lock);
    total += count;
    finished++;
    printf("  Thread %ld (tid %ld): %ld Primzahlen gefunden\n", id, (long)syscall(SYS_gettid), count);
    pthread_cond_signal(&done_cv);
    pthread_mutex_unlock(&lock);
    return (void *)count;
}

int main(void) {
    pthread_t t[N];
    printf("Linux-Threads auf RostOS: %d Threads zählen Primzahlen unter 200000 (pid %d)\n", N, getpid());
    for (long i = 0; i < N; i++) pthread_create(&t[i], NULL, work, (void *)i);
    pthread_mutex_lock(&lock);
    while (finished < N) pthread_cond_wait(&done_cv, &lock);
    pthread_mutex_unlock(&lock);
    long sum = 0;
    for (int i = 0; i < N; i++) { void *r; pthread_join(t[i], &r); sum += (long)r; }
    printf("Zusammen: %ld Primzahlen (erwartet 17984) - %s\n", total, (sum == total && total == 17984) ? "richtig" : "FEHLER");
    return 0;
}

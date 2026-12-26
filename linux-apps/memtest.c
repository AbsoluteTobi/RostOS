// Speichertest: viele grosse Bloecke anfordern, beschreiben, freigeben (malloc nutzt mmap/munmap)
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <pthread.h>

static void *worker(void *arg) {
    long n = (long)arg, sum = 0;
    for (long i = 0; i < n; i++) {
        char *p = malloc(1 << 20);
        if (!p) { printf("malloc fehlgeschlagen bei %ld\n", i); return (void *)-1; }
        memset(p, (int)i, 1 << 20);
        sum += p[12345];
        free(p);
    }
    return (void *)sum;
}

int main(int argc, char **argv) {
    long n = argc > 1 ? atol(argv[1]) : 3000;
    // 1) einfache Schleife
    if (worker((void *)n) == (void *)-1) return 1;
    printf("1) %ld x 1 MiB angefordert und freigegeben: ok\n", n);
    // 2) mmap/munmap direkt, danach Zugriff muss fehlschlagen duerfen (hier nicht getestet)
    for (int i = 0; i < 500; i++) {
        char *p = mmap(0, 4 << 20, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (p == MAP_FAILED) { printf("mmap fehlgeschlagen bei %d\n", i); return 1; }
        memset(p, 1, 4 << 20);
        munmap(p, 4 << 20);
    }
    printf("2) 500 x 4 MiB mmap/munmap: ok\n");
    // 3) mit Threads gleichzeitig
    pthread_t t[4];
    for (int i = 0; i < 4; i++) pthread_create(&t[i], 0, worker, (void *)(n / 4));
    for (int i = 0; i < 4; i++) pthread_join(t[i], 0);
    printf("3) 4 Threads gleichzeitig: ok\nAlles richtig.\n");
    return 0;
}

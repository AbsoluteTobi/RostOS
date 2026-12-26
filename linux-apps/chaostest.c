// Chaostest: schickt dem Kernel zufaellige Systemaufrufe und kaputte Fensternachrichten.
//   chaostest [Startwert] [Runden]    oder    chaostest bombe
// Abstuerzen darf nur dieses Programm, nie RostOS. Laeuft im Kaefig (nur /tmp/chaos ist beschreibbar).
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <pthread.h>
#include <unistd.h>
static __thread uint64_t x;
static uint64_t r(uint64_t n) { x ^= x << 13; x ^= x >> 7; x ^= x << 17; return n ? (x >> 13) % n : x; }
static char *mem, *gem; // gem: wird von anderen Threads staendig ein- und ausgehaengt
static uint64_t wert(void) {
    static const uint64_t bes[] = { 0, 1, 2, 3, 7, 8, 4095, 4096, 4097, 0x7fffffff, 0x80000000ull, 0xffffffffull, 0x7fffffffffffffffull, 0x8000000000000000ull,
        0xffffffff80000000ull, 0xffff800000000000ull, 0x100000, 0x200000, 0x10000000000ull, 0x7ffffffff000ull, 0x800000000000ull, ~0ull, ~0ull - 7, ~0ull - 4095 };
    switch (r(8)) {
        case 0: return bes[r(sizeof bes / 8)];
        case 1: return r(40);
        case 2: return r(0x10000);
        case 3: return gem ? (uint64_t)gem + r(65536) : r(0);
        case 4: return (uint64_t)mem + r(65536);
        case 5: return (uint64_t)mem + 65536 - r(32);      // Rand: dahinter ist nichts
        case 6: return (uint64_t)mem + (r(16) << 12);
        default: return 1ull << r(64);
    }
}
static void fuellen(void) {
    for (int i = 0; i < 64; i++) ((uint64_t *)mem)[r(8192)] = wert();
    static const char *n[] = { "/tmp/chaos/a", "/tmp/chaos/b", "/tmp/chaos", "/proc/self/fd/5", "/proc/self/maps", "/dev/zero", "/", "", "../..", "/run/wayland-0", "/tmp/chaos/a/b/c", "/proc/self/exe" };
    for (int i = 0; i < 12; i++) strcpy(mem + 4096 * i, n[i]);
}
static void aufrufe(int runden) {
    // nicht: exit, fork-Familie (Bombe), pause/sleep, kill an sich, Signalmaske
    static const short nicht[] = { 60, 231, 56, 57, 58, 435, 34, 35, 230, 62, 200, 234, 13, 14, 15, 37, 38, 130, 61, 247, 128, 23, 7, 270, 271, 232, 281, 202, 11, 10, 12, 59, 322 };
    for (int i = 0; i < runden; i++) {
        if (r(50) == 0) fuellen();
        long nr = r(12) ? r(335) : 424 + r(40);
        int weg = 0;
        for (unsigned k = 0; k < sizeof nicht / 2; k++) weg |= nicht[k] == nr;
        // munmap, mprotect, brk nur mit eigenem Bereich, sonst ist das Programm sofort weg
        if (weg && (nr == 10 || nr == 11) && r(4)) { void *p = mmap(0, 65536, 3, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0); syscall(nr, p + (r(16) << 12), wert(), r(8)); continue; }
        if (weg) continue;
        if (nr == 9) { syscall(9, r(2) ? 0 : wert(), wert(), r(8), (r(0) & ~0x10) | 0x20, wert(), wert()); continue; }
        if (nr == 157 && r(2)) continue;
        // alles, was warten koennte: nach 50 ms weiter
        struct { long a, b, c, d; } t = { 0, 0, 0, 50000 };
        syscall(38, 0, &t, 0);
        syscall(nr, wert(), wert(), wert(), wert(), wert(), wert());
        for (int f = 3 + r(60); f > 40; f--) close(f);
    }
}
static volatile int schluss;
static void *umbau(void *a) {
    x = (uint64_t)a;
    while (!schluss) {
        char *p = gem + (r(16) << 12); long l = (1 + r(8)) << 12; if (p + l > gem + 65536) l = 4096;
        switch (r(6)) {
            case 0: munmap(p, l); break;
            case 1: mmap(p, l, 3, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0); break;
            case 2: madvise(p, l, MADV_DONTNEED); break;
            case 3: mprotect(p, l, r(8)); break;
            case 4: { int f = memfd_create("g", 0); ftruncate(f, 65536); mmap(p, l, 3, MAP_SHARED | MAP_FIXED, f, 0); close(f); break; }
            case 5: { char *q = mremap(p, l, l * 2, MREMAP_MAYMOVE); if (q != MAP_FAILED) munmap(q, l * 2); mmap(p, l, 3, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0); break; }
        }
    }
    return 0;
}
static void aufrufe(int);
static void *mit(void *a) { x = (uint64_t)a; aufrufe(500); return 0; }
static void *kurz(void *a) { return a; }
// Wettrennen: vier Threads rufen den Kernel, zwei bauen dabei den Speicher um, einer startet Threads
static void faeden(void) {
    gem = mmap(0, 65536, 3, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    pthread_t t[6];
    for (int i = 0; i < 6; i++) pthread_create(&t[i], 0, i < 4 ? mit : umbau, (void *)(r(0) | 1));
    for (int i = 0; i < 100; i++) { pthread_t k; if (!pthread_create(&k, 0, kurz, 0)) pthread_join(k, 0); }
    for (int i = 0; i < 4; i++) pthread_join(t[i], 0);
    schluss = 1;
    if (r(2)) for (int i = 4; i < 6; i++) pthread_join(t[i], 0); // sonst: Ende, waehrend sie noch laufen
}
static void fenster(int runden) {
    for (int i = 0; i < runden; i++) {
        int s = socket(AF_UNIX, SOCK_STREAM, 0); struct sockaddr_un u = { AF_UNIX }; strcpy(u.sun_path, "/run/wayland-0");
        if (connect(s, (void *)&u, sizeof u)) { perror("wayland"); return; }
        fcntl(s, F_SETFL, O_NONBLOCK);
        uint32_t b[256]; int n = 0;
#define M(o, op, len) (b[n++] = (o), b[n++] = (uint32_t)(len) << 16 | (op))
        M(1, 1, 12); b[n++] = 2;                                   // get_registry -> 2
        // alle Schnittstellen der Reihe nach binden: Nummern 3..12
        static const char *g[] = { "wl_compositor", "wl_shm", "xdg_wm_base", "wl_seat", "wl_output", "wl_data_device_manager", "wl_subcompositor", "wp_viewporter", "zxdg_decoration_manager_v1", "wl_drm" };
        for (int k = 0; k < 10; k++) { int l = strlen(g[k]) + 1, w = (l + 3) / 4; M(2, 0, 8 + 4 + 4 + w * 4 + 8); b[n++] = 1 + k; b[n++] = l; memset(b + n, 0, w * 4); strcpy((char *)(b + n), g[k]); n += w; b[n++] = 1 + r(6); b[n++] = 3 + k; }
        M(3, 0, 12); b[n++] = 20;                                  // Oberflaeche 20
        M(5, 2, 16); b[n++] = 21; b[n++] = 20;                     // xdg_surface 21
        M(21, 1, 12); b[n++] = 22;                                 // Fenster 22
        int fd = memfd_create("c", 0); ftruncate(fd, r(4) ? 65536 : r(65536));
        struct iovec v = { b, n * 4 }; char c[CMSG_SPACE(4)]; memset(c, 0, sizeof c);
        struct msghdr m = { 0 }; m.msg_iov = &v; m.msg_iovlen = 1;
        send(s, b, n * 4, 0); n = 0;
        M(4, 0, 16); b[n++] = 23; b[n++] = r(3) ? 65536 : (uint32_t)wert();   // Speicher 23 (create_pool, mit Datei)
        v.iov_len = n * 4; m.msg_control = c; m.msg_controllen = sizeof c;
        struct cmsghdr *h = CMSG_FIRSTHDR(&m); h->cmsg_level = SOL_SOCKET; h->cmsg_type = SCM_RIGHTS; h->cmsg_len = CMSG_LEN(4); memcpy(CMSG_DATA(h), &fd, 4);
        sendmsg(s, &m, 0); n = 0;
        // Puffer mit unmoeglichen Massen
        int gut = r(2);
        M(23, 0, 32); b[n++] = 24; b[n++] = gut ? 0 : (uint32_t)wert(); b[n++] = gut ? 64 : (uint32_t)wert(); b[n++] = gut ? 64 : (uint32_t)wert(); b[n++] = gut ? 256 : (uint32_t)wert(); b[n++] = r(3);
        M(20, 1, 20); b[n++] = 24; b[n++] = r(4) ? 0 : (uint32_t)wert(); b[n++] = r(4) ? 0 : (uint32_t)wert();
        if (gut && r(3) == 0) M(23, 2, 12), b[n++] = (uint32_t)wert();
        M(20, 6, 8); if (r(3) == 0) { send(s, b, n * 4, 0); n = 0; ftruncate(fd, 0); }     // Speicher unter dem Fenster wegziehen
        for (int k = 0; k < 40 && n < 230; k++) {
            int w = r(7); uint32_t len = r(10) ? 8 + w * 4 : (uint32_t)r(70000);
            M(r(5) ? 1 + r(26) : (uint32_t)wert(), r(20), len & 0xffff);
            for (int j = 0; j < w; j++) b[n++] = r(2) ? 1 + r(40) : (uint32_t)wert();
        }
        send(s, b, r(4) ? n * 4 : r(n * 4), 0);
        char weg[4096]; for (int k = 0; k < 3; k++) { recv(s, weg, sizeof weg, 0); if (r(4) == 0) usleep(1000); }
        close(fd); close(s);
    }
}
// Bomben: ein Programm will alles haben. Es darf scheitern, RostOS nicht
static void bombe(int art) {
    if (art == 0) for (;;) { char *p = mmap(0, 64 << 20, 3, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0); if (p == MAP_FAILED) _exit(3); for (long i = 0; i < 64 << 20; i += 4096) p[i] = 1; }
    if (art == 1) for (;;) { int f = memfd_create("b", 0); if (f < 0 || ftruncate(f, 200 << 20)) _exit(3); }
    if (art == 2) { static char b[1 << 20]; long g = 0; for (;;) { int p[2]; if (pipe(p)) _exit(3); fcntl(p[1], F_SETFL, O_NONBLOCK); int r; while ((r = write(p[1], b, sizeof b)) > 0) g += r; if (g > (2l << 30)) _exit(3); } }
    if (art == 3) { for (int i = 0; i < 4000; i++) { pid_t k = fork(); if (k < 0) break; if (!k) { usleep(1500000); _exit(0); } } while (wait(0) > 0); _exit(3); }
    if (art == 4) { int p[2]; pipe(p); if (!fork()) { close(p[1]); static char b[65536]; long g = 0; int r; usleep(300000); while ((r = read(p[0], b, sizeof b)) > 0) g += r; _exit(g != 100l << 20); }
        close(p[0]); char *b = malloc(100 << 20); memset(b, 7, 100 << 20); long g = 0; while (g < 100 << 20) { long r = write(p[1], b + g, (100 << 20) - g); if (r <= 0) _exit(1); g += r; } close(p[1]); int st; wait(&st); _exit(st ? 1 : 3); }
}
int main(int n, char **a) {
    if (n > 1 && !strcmp(a[1], "bombe")) {
        static const char *w[] = { "aller Arbeitsspeicher", "geteilter Speicher", "volle Leitungen", "4000 Programme", "100 MB durch eine Leitung" };
        for (int i = 0; i < 5; i++) {
            fflush(stdout); pid_t k = fork(); if (!k) bombe(i);
            int st; waitpid(k, &st, 0);
            int gut = i != 4 || (WIFEXITED(st) && WEXITSTATUS(st) == 3);
            printf("%s %s: %s\n", gut ? "[ok]    " : "[FEHLER]", w[i], WIFSIGNALED(st) ? "Programm beendet" : i == 4 ? "angekommen" : "abgelehnt"); 
        }
        return 0;
    }
    uint64_t start = n > 1 ? strtoull(a[1], 0, 0) : 4711; int runden = n > 2 ? atoi(a[2]) : 60;
    signal(SIGPIPE, SIG_IGN);
    mkdir("/tmp/chaos", 0755); chdir("/tmp/chaos");
    if (prctl(0x524F5354, "r /bin\nr /lib\nr /lib64\nr /usr\nw /tmp/chaos\n", 0, 0, 0)) { perror("Kaefig"); return 1; }
    int ende[2] = { 0, 0 };
    for (int i = 0; i < runden; i++) {
        fflush(stdout); pid_t k = fork();
        if (!k) {
            x = (start + i) * 0x9E3779B97F4A7C15ull | 1; r(0);
            int nul = open("/dev/null", O_RDWR); dup2(nul, 0); dup2(nul, 1); dup2(nul, 2);
            mem = mmap(0, 65536 + 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0); munmap(mem + 65536, 4096);
            fuellen(); signal(SIGALRM, SIG_IGN);
            // eigener Handler, damit wartende Aufrufe mit EINTR enden
            struct sigaction sa = { 0 }; sa.sa_handler = (void (*)(int))fuellen; sigaction(SIGALRM, &sa, 0);
            if (i % 4 == 2) fenster(12); else if (i % 4 == 3) faeden(); else aufrufe(1500);
            _exit(0);
        }
        int st = 0, w = 0;
        while (waitpid(k, &st, WNOHANG) == 0 && w++ < 400) usleep(20000);
        if (w >= 400) { kill(k, SIGKILL); waitpid(k, &st, 0); }
        ende[st != 0]++;
        if (i % 10 == 9) printf("%d Runden (Startwert %llu)\n", i + 1, (unsigned long long)start);
    }
    printf("RostOS steht noch: %d Runden, davon %d vorzeitig beendet\n", runden, ende[1]);
    return 0;
}

// Rechte im Speicher und Angriffe auf den Kernel ueber Register, Signale und kaputte Programme.
// Jeder Versuch laeuft in einem eigenen Kind: abstuerzen darf nur das Kind, nie RostOS.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>
static int fehler;
static const int konst[1024] = { 1, 2, 3 };
#define TOT 1   // Kind muss abstuerzen
#define GUT 0   // Kind muss mit 0 enden
#define EGAL 2  // Hauptsache RostOS laeuft weiter
static void pruefe(const char *was, void (*f)(void), int soll) {
    fflush(stdout); pid_t k = fork();
    if (!k) { f(); _exit(0); }
    int st; waitpid(k, &st, 0);
    int ok = soll == EGAL || (soll == TOT ? WIFSIGNALED(st) || WEXITSTATUS(st) >= 128 : WIFEXITED(st) && !WEXITSTATUS(st));
    printf("%s %s (Status %x)\n", ok ? "[ok]    " : "[FEHLER]", was, st); fehler += !ok;
}
static char *seite(int prot) { char *p = mmap(0, 16384, 3, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0); memset(p, 7, 8192); mprotect(p, 16384, prot); return p; }
static void ro_schreiben(void) { *(volatile char *)seite(PROT_READ) = 1; }
static void ro_unbenutzt(void) { ((volatile char *)seite(PROT_READ))[12288] = 1; }
static void ro_lesen(void) { volatile char *p = seite(PROT_READ); if (p[0] != 7 || p[12288]) _exit(1); }
static void none_lesen(void) { if (*(volatile char *)seite(PROT_NONE)) _exit(1); }
static void none_unbenutzt(void) { if (((volatile char *)seite(PROT_NONE))[12288]) _exit(1); }
static void wieder(void) { char *p = seite(PROT_NONE); mprotect(p, 16384, 3); if (p[5] != 7) _exit(1); p[5] = 8; p[12300] = 1; mprotect(p, 16384, 1); if (p[5] != 8 || p[12300] != 1) _exit(2); }
static void code_schreiben(void) { *(volatile char *)(void *)ro_lesen = 0xCC; }
static void konst_schreiben(void) { *(volatile int *)&konst[5] = 1; }
static void libc_schreiben(void) { *(volatile char *)(void *)strlen = 0xCC; }
static int nullfd(void) { return open("/dev/zero", O_RDONLY); }
static void kern_ro(void) { char *p = seite(PROT_READ); if (read(nullfd(), p, 64) != -1 || errno != EFAULT || p[0] != 7) _exit(1); }
static void kern_libc(void) { unsigned char v = *(unsigned char *)(void *)strlen; int r = read(nullfd(), (void *)strlen, 1); if (r != -1 || *(unsigned char *)(void *)strlen != v) _exit(1); }
static void kern_code(void) { if (read(nullfd(), (void *)ro_lesen, 1) != -1) _exit(1); }
// private Kopie eines memfd genau ueber die libc legen: die libc der anderen darf sich nicht aendern
static void ueberdecken(void) {
    char *s = (char *)((uintptr_t)strlen & ~4095ul); int f = memfd_create("x", 0); if (ftruncate(f, 4096)) _exit(1);
    char muell[4096]; memset(muell, 0xCC, 4096); if (write(f, muell, 4096) != 4096) _exit(2);
    syscall(SYS_mmap, s, 4096, 5, MAP_PRIVATE | MAP_FIXED, f, 0); syscall(SYS_exit_group, 0);
}
static void libc_heil(void) { if (strlen("sieben!") != 7) _exit(1); }
static void leck(void) { // 24 GB geteilter Speicher nacheinander: alles muss wieder frei werden
    for (int i = 0; i < 3000; i++) { int f = memfd_create("b", 0); if (ftruncate(f, 8 << 20)) _exit(1); char *p = mmap(0, 8 << 20, 3, MAP_SHARED, f, 0); if (p == MAP_FAILED) _exit(2); p[i] = 1; munmap(p, 8 << 20); close(f); if (i % 50 == 49) usleep(60000); }
}
static void teilweise(void) { // Teile aushaengen, der Rest muss stimmen
    int f = memfd_create("t", 0); if (ftruncate(f, 40960)) _exit(1); char *p = mmap(0, 40960, 3, MAP_SHARED, f, 0), *q = mmap(0, 40960, 3, MAP_SHARED, f, 0);
    for (int i = 0; i < 10; i++) p[i * 4096] = i + 1;
    munmap(p + 8192, 8192); munmap(p, 4096); munmap(p + 36864, 4096); close(f);
    char *n = mremap(p + 16384, 8192, 16384, MREMAP_MAYMOVE); if (n == MAP_FAILED) _exit(2);
    n[0] = 77; if (q[16384] != 77 || n[4096] != 6 || p[4096] != 2 || q[8192] != 3) _exit(3);
    munmap(q, 40960); usleep(100000); char *z = mmap(0, 1 << 20, 3, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0); memset(z, 9, 1 << 20);
    if (n[0] != 77 || p[4096] != 2 || p[24576 + 4096] != 8) _exit(4);
}
static void h(int s) {}
static void hand(unsigned long a) { struct { unsigned long h, fl, r, m; } k = { a, 0x04000000, a, 0 }; syscall(SYS_rt_sigaction, SIGUSR1, &k, 0, 8); kill(getpid(), SIGUSR1); }
static void handler1(void) { hand(0x8000000000000000ul); }
static void handler2(void) { hand(0xffff800000000000ul); }
static void handler3(void) { hand(0xffffffff80200000ul); }
static unsigned long mx;
static void frame_h(int s, siginfo_t *i, void *u) { // gespeicherten Rahmen verbiegen: 512 Byte FPU, dann Register
    unsigned long *uc = u; char *sv = (char *)uc[126]; if (mx) { *(unsigned *)(sv + 24) = 0xffffffff; return; }
    unsigned long *r = (unsigned long *)(sv + 512); r[17] = 0xdead000000000000ul; r[18] = 0; r[19] = ~0ul; r[21] = 0;
}
static void rahmen(void) { struct sigaction a = { 0 }; a.sa_sigaction = frame_h; a.sa_flags = SA_SIGINFO; sigaction(SIGUSR1, &a, 0); kill(getpid(), SIGUSR1); usleep(1000); }
static void rahmen_mx(void) { mx = 1; rahmen(); }
static void tls(void) { syscall(SYS_clone, 0x80000 | SIGCHLD, 0, 0, 0, 0xdead000000000000ul); }
static void tls2(void) { static char st[65536]; syscall(SYS_clone, 0x80000 | 0x100 | 0x10000 | 0x800 | 0x200 | 0x400, st + 65000, 0, 0, 0x8000000000000000ul); usleep(100000); syscall(SYS_exit_group, 0); }
static unsigned char elf[1 << 16]; static long en;
static void starte(void) { int f = open("/tmp/kaputt", O_CREAT | O_TRUNC | O_WRONLY, 0755); if (write(f, elf, en) != en) _exit(1); close(f); char *a[] = { "kaputt", 0 }; execve("/tmp/kaputt", a, a + 1); _exit(0); }
static uint64_t z = 88172645463325252ull; static uint64_t zu(void) { z ^= z << 13; z ^= z >> 7; return z ^= z << 17; }
int main(int n, char **a) {
    if (n && !strcmp(a[0], "kaputt")) return 0; // so verstuemmelt, dass es noch laeuft
    signal(SIGUSR2, h);
    pruefe("nur lesen: schreiben verboten", ro_schreiben, TOT);
    pruefe("nur lesen, noch unbenutzt", ro_unbenutzt, TOT);
    pruefe("nur lesen: lesen erlaubt", ro_lesen, GUT);
    pruefe("kein Zugriff", none_lesen, TOT);
    pruefe("kein Zugriff, noch unbenutzt", none_unbenutzt, TOT);
    pruefe("Rechte zuruecknehmen und wiedergeben", wieder, GUT);
    pruefe("eigenen Code ueberschreiben", code_schreiben, TOT);
    pruefe("Konstanten ueberschreiben", konst_schreiben, TOT);
    pruefe("Bibliothek ueberschreiben", libc_schreiben, TOT);
    pruefe("Kernel in 'nur lesen' schreiben lassen", kern_ro, GUT);
    pruefe("Kernel in die Bibliothek schreiben lassen", kern_libc, GUT);
    pruefe("Kernel in den Code schreiben lassen", kern_code, GUT);
    pruefe("Bibliothek ueberdecken", ueberdecken, EGAL);
    pruefe("... die der anderen ist heil", libc_heil, GUT);
    pruefe("geteilter Speicher wird wieder frei", leck, GUT);
    pruefe("geteilten Speicher teilweise aushaengen", teilweise, GUT);
    pruefe("Signal-Handler an unmoeglicher Adresse", handler1, TOT);
    pruefe("Signal-Handler im Kernel (1)", handler2, TOT);
    pruefe("Signal-Handler im Kernel (2)", handler3, TOT);
    pruefe("gefaelschter Signal-Rahmen", rahmen, TOT);
    pruefe("gefaelschter FPU-Zustand", rahmen_mx, EGAL);
    pruefe("fork mit unmoeglichem TLS", tls, EGAL);
    pruefe("Thread mit unmoeglichem TLS", tls2, EGAL);
    int f = open("/bin/rechtetest", O_RDONLY); en = read(f, elf, sizeof elf); close(f);
    static unsigned char gut[1 << 16]; memcpy(gut, elf, en); int phn = gut[56];
    uint64_t *off = (uint64_t *)(elf + 64 + 56 * 2 + 8); // drittes Segment
    *off = -4096ull; ((uint64_t *)(elf + 64 + 112 + 32))[0] = 8192; ((uint64_t *)(elf + 64 + 112 + 40))[0] = 8192; *(uint32_t *)(elf + 64 + 112) = 1;
    pruefe("Programm liest vor seinem Anfang", starte, EGAL);
    memcpy(elf, gut, en); *(uint64_t *)(elf + 24) = 0xdead000000000000ul; pruefe("Programm mit unmoeglichem Einstieg", starte, EGAL);
    int st, k; fflush(stdout);
    for (int i = 0; i < 150; i++) { memcpy(elf, gut, en); int m = 1 + zu() % 6; while (m--) { int o = zu() % (64 + 56 * phn); if (zu() & 1) elf[o] = zu(); else memset(elf + (o & ~7), zu() & 1 ? 255 : 0, 8); }
        if (!(k = fork())) { int x = open("/dev/null", O_WRONLY); dup2(x, 1); dup2(x, 2); alarm(2); starte(); } waitpid(k, &st, 0); }
    printf("[ok]     150 verstuemmelte Programme gestartet\n");
    printf(fehler ? "%d FEHLER\n" : "Alles in Ordnung, RostOS steht\n", fehler);
    return fehler != 0;
}

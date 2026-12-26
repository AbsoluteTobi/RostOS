// Test: grosse Dateien (ueber 16 MiB), Teilen des Dateiinhalts zwischen Programmen, mremap
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/sysinfo.h>
#include <sys/wait.h>
#include <unistd.h>

#define MB (1024L * 1024L)
#define DATEI "/tmp/gross.bin"
#define GROSS (96 * MB)

static int fehler = 0;
static void pruefe(const char *was, int ok) {
    printf("%s %s\n", ok ? "[OK]    " : "[FEHLER]", was);
    fflush(stdout);
    if (!ok) fehler++;
}
// schlecht komprimierbares, aber berechenbares Muster
static unsigned wert(unsigned long i) { unsigned x = i * 2654435761u; return x ^ (x >> 13); }
static long frei_mb(void) { struct sysinfo s; sysinfo(&s); return s.freeram * s.mem_unit / MB; }

int main(void) {
    unsigned *buf = malloc(4 * MB);
    int fd = open(DATEI, O_CREAT | O_TRUNC | O_WRONLY, 0644), ok = fd >= 0;
    for (long o = 0; ok && o < GROSS; o += 4 * MB) {
        for (long k = 0; k < MB; k++) buf[k] = wert(o / 4 + k);
        ok = write(fd, buf, 4 * MB) == 4 * MB;
    }
    if (close(fd)) ok = 0;
    pruefe("96-MiB-Datei schreiben", ok);

    struct stat st;
    fd = open(DATEI, O_RDONLY);
    pruefe("Groesse stimmt", fd >= 0 && !fstat(fd, &st) && st.st_size == GROSS);
    ok = 1;
    for (long o = 0; ok && o < GROSS; o += 4 * MB) {
        ok = read(fd, buf, 4 * MB) == 4 * MB;
        for (long k = 0; ok && k < MB; k++) ok = buf[k] == wert(o / 4 + k);
    }
    pruefe("Inhalt zurueckgelesen", ok);

    // vier Kindprozesse mit derselben offenen Datei duerfen kaum Speicher kosten
    long vorher = frei_mb();
    int p[2], q[2]; char c;
    if (pipe(p) || pipe(q)) return 1;
    for (int i = 0; i < 4; i++) if (!fork()) {
        int f = open(DATEI, O_RDONLY);
        c = f >= 0;
        if (write(p[1], &c, 1) != 1) _exit(1);
        close(q[1]);
        if (read(q[0], &c, 1) != 0) _exit(1); // wartet auf das Ende des Tests
        _exit(0);
    }
    ok = 1;
    for (int i = 0; i < 4; i++) if (read(p[0], &c, 1) != 1 || !c) ok = 0;
    long weg = vorher - frei_mb();
    close(q[0]); close(q[1]);
    while (wait(NULL) > 0) {}
    printf("         4 Programme mit der Datei offen: %ld MiB\n", weg);
    pruefe("Inhalt wird geteilt (unter 96 MiB)", ok && weg < 96);

    // Kopie beim Schreiben: Aenderungen duerfen die zweite offene Datei nicht stoeren
    int w = open(DATEI, O_RDWR);
    unsigned x = 0x12345678, y = 0;
    unsigned x2 = 0x9ABCDEF0, y2 = 0;
    ok = write(w, &x, 4) == 4 && pwrite(w, &x2, 4, 8 * MB) == 4 && lseek(w, 0, SEEK_CUR) == 4 && !fsync(w) && !close(w);
    w = open(DATEI, O_RDONLY);
    ok = ok && read(w, &y, 4) == 4 && y == x && pread(w, &y2, 4, 8 * MB) == 4 && y2 == x2 && lseek(w, 0, SEEK_END) == GROSS;
    close(w); close(fd);
    pruefe("Aendern einer grossen Datei (write, pwrite, fsync)", ok);

    unsigned *m = mmap(0, 8 * MB, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    for (long k = 0; k < 2 * MB; k++) m[k] = wert(k);
    // Nachbar dahinter erzwingt meist das Umziehen
    void *n = mmap(0, 4096, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    unsigned *g = mremap(m, 8 * MB, 64 * MB, MREMAP_MAYMOVE);
    ok = g != MAP_FAILED;
    for (long k = 0; ok && k < 2 * MB; k++) ok = g[k] == wert(k);
    for (long k = 2 * MB; ok && k < 16 * MB; k += 997) ok = g[k] == 0;
    pruefe("mremap vergroessern (Inhalt + Nullen)", ok);
    if (ok) {
        g[16 * MB - 1] = 7;
        unsigned *k = mremap(g, 64 * MB, 4 * MB, 0);
        ok = k == g;
        for (long i = 0; ok && i < MB; i++) ok = g[i] == wert(i);
        pruefe("mremap verkleinern", ok);
        munmap(g, 4 * MB);
    }
    munmap(n, 4096);

    char *r = malloc(1 * MB); // realloc grosser Bloecke benutzt mremap
    memset(r, 0x5A, MB);
    ok = 1;
    for (int i = 2; ok && i <= 128; i *= 2) {
        r = realloc(r, i * MB);
        ok = r && r[0] == 0x5A && r[MB - 1] == 0x5A;
        if (ok) memset(r, 0x5A, i * MB);
    }
    pruefe("realloc bis 128 MiB", ok);
    free(r);
    unlink(DATEI);
    printf(fehler ? "%d Fehler\n" : "Alles in Ordnung\n", fehler);
    return fehler != 0;
}

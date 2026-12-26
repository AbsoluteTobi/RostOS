// Startet ein Programm im RostOS-Kaefig: es sieht nur die angegebenen Ordner.
//   kaefig -r /usr -w /home/Downloads -- programm [werte]
// -r: lesen und starten, -w: lesen und schreiben (Programme dort lassen sich nicht starten)
#include <stdio.h>
#include <string.h>
#include <sys/prctl.h>
#include <unistd.h>
int main(int n, char **a) {
    static char t[8192];
    size_t l = 0;
    int i = 1;
    for (; i + 1 < n && (!strcmp(a[i], "-r") || !strcmp(a[i], "-w")); i += 2) {
        int k = snprintf(t + l, sizeof t - l, "%c %s\n", a[i][1], a[i + 1]);
        if (k < 0 || l + k >= sizeof t || strchr(a[i + 1], '\n')) { fprintf(stderr, "kaefig: ungueltige Liste\n"); return 125; }
        l += k;
    }
    if (i < n && !strcmp(a[i], "--")) i++;
    if (i >= n || !l) { fprintf(stderr, "So geht es: kaefig -r ORDNER -w ORDNER -- PROGRAMM [WERTE]\n"); return 125; }
    // Ohne Kaefig wird nichts gestartet
    if (prctl(0x524F5354, t, 0, 0, 0)) { perror("kaefig"); return 125; }
    execvp(a[i], a + i);
    perror(a[i]);
    return 126;
}

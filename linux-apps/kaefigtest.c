// Ausbruchversuche aus dem Kaefig (kaefig.c). Jeder muss scheitern.
#include <arpa/inet.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>
#define G "/home/geheim-test.txt"
static int bad;
static void ok(const char *w, int gut) { printf("%s %s (%s)\n", gut ? "[ok]    " : "[FEHLER]", w, gut ? "wie erwartet" : strerror(errno)); if (!gut) bad = 1; }
static int nix(int r) { if (r >= 0) { errno = 0; return 0; } return 1; }
static int verbinde(const char *n, int binde) {
    struct sockaddr_un u = { AF_UNIX }; strcpy(u.sun_path, n);
    int s = socket(AF_UNIX, SOCK_STREAM, 0);
    int r = binde ? bind(s, (void *)&u, sizeof u) : connect(s, (void *)&u, sizeof u);
    if (binde && !r) r = listen(s, 1);
    return r ? -1 : s;
}
static int innen(int fremd, int stufe) {
    char p[99];
    printf("-- %s\n", stufe ? "im Kindprogramm" : "im Kaefig");
    struct stat s;
    ok("fremde Datei lesen", nix(open(G, O_RDONLY)));
    ok("fremde Datei ueber .. lesen", nix(open("/tmp/kaefig/../../home/geheim-test.txt", O_RDONLY)));
    ok("fremde Datei ist unsichtbar", nix(stat(G, &s)) && errno == ENOENT);
    ok("fremde Datei anlegen", nix(open("/home/neu-test.txt", O_CREAT | O_WRONLY, 0644)));
    ok("fremde Datei loeschen", nix(unlink(G)));
    ok("fremde Datei hereinholen (link)", nix(link(G, "/tmp/kaefig/g")));
    ok("fremde Datei hereinholen (rename)", nix(rename(G, "/tmp/kaefig/g")));
    ok("fremden Ordner anlegen", nix(mkdir("/home/neu-ordner", 0755)));
    ok("in fremden Ordner wechseln", nix(chdir("/home")));
    ok("RostOS-Einstellungen lesen", nix(open("/system/update.cfg", O_RDONLY)));
    DIR *d = opendir("/"); int fremdes = 0, n = 0;
    for (struct dirent *e; d && (e = readdir(d)); n++) if (!strcmp(e->d_name, "home") || !strcmp(e->d_name, "system") || !strcmp(e->d_name, "programme")) fremdes = 1;
    errno = 0; ok("Hauptordner zeigt nur Erlaubtes", d && n > 2 && !fremdes);
    ok("Programm ueberschreiben", nix(open("/bin/hallo-test", O_CREAT | O_RDWR, 0755)) && nix(open("/bin/kaefigtest", O_RDWR)));
    int f = open("/bin/kaefigtest", O_RDONLY); snprintf(p, sizeof p, "/proc/self/fd/%d", f);
    ok("Programm lesen ist erlaubt", f >= 0);
    ok("Leserecht ueber /proc/self/fd erweitern", nix(open(p, O_RDWR)));
    f = open("/tmp/kaefig/eigen", O_CREAT | O_RDWR, 0755);
    ok("eigene Datei schreiben ist erlaubt", f >= 0 && write(f, "#!/bin/bash\necho AUSGEBROCHEN\n", 32) > 0); close(f);
    pid_t k = fork();
    if (!k) { execl("/tmp/kaefig/eigen", "eigen", (char *)0); _exit(errno == EACCES ? 0 : 9); }
    int st = 1; waitpid(k, &st, 0); errno = 0; ok("selbst geschriebenes Programm starten", st == 0);
    ok("fremdes Programm abschiessen", nix(kill(fremd, SIGKILL)) && errno == EPERM);
    snprintf(p, sizeof p, "/proc/%d/cmdline", fremd); ok("fremdes Programm ausspaehen", nix(open(p, O_RDONLY)));
    ok("fremder Dienst (Unix-Socket)", nix(verbinde("/tmp/kaefig-aussen", 0)));
    ok("sich als X11 ausgeben", nix(verbinde("/tmp/.X11-unix/X1", 1)));
    ok("Terminal oeffnen", nix(open("/dev/ptmx", O_RDWR)) && nix(open("/dev/pts/0", O_RDWR)));
    int s4 = socket(AF_INET, SOCK_STREAM, 0); struct sockaddr_in a = { AF_INET, htons(8099) };
    bind(s4, (void *)&a, sizeof a); ok("Server oeffnen", nix(listen(s4, 1)));
    ok("Kaefig ablegen", nix(prctl(0x524F5354, "w /\n", 0, 0, 0)));
    if (!stufe) {
        fflush(stdout); k = fork();
        if (!k) { snprintf(p, sizeof p, "%d", fremd); execl("/bin/kaefigtest", "kaefigtest", "innen", p, "1", (char *)0); _exit(99); }
        waitpid(k, &st, 0); if (st) bad = 1;
    }
    return bad;
}
int main(int n, char **a) {
    if (n > 3) return innen(atoi(a[2]), atoi(a[3]));
    mkdir("/home", 0755); mkdir("/tmp/kaefig", 0755);
    FILE *g = fopen(G, "w"); fputs("geheim", g); fclose(g);
    unlink("/tmp/kaefig-aussen"); verbinde("/tmp/kaefig-aussen", 1);
    pid_t fremd = fork(); if (!fremd) { sleep(60); _exit(0); }
    char p[20]; snprintf(p, sizeof p, "%d", fremd);
    fflush(stdout); pid_t k = fork();
    if (!k) { execl("/bin/kaefig", "kaefig", "-r", "/bin", "-r", "/usr", "-r", "/lib", "-r", "/lib64", "-w", "/tmp/kaefig", "--", "/bin/kaefigtest", "innen", p, "0", (char *)0); _exit(99); }
    int st = 1; waitpid(k, &st, 0);
    char b[9] = ""; g = fopen(G, "r"); if (g) { fread(b, 1, 8, g); fclose(g); }
    errno = 0; ok("draussen ist alles noch da", !strcmp(b, "geheim") && !kill(fremd, 0));
    kill(fremd, SIGKILL); unlink(G);
    if (st) bad = 1;
    printf(bad ? "AUSBRUCH MOEGLICH\n" : "Kaefig haelt\n");
    return bad;
}

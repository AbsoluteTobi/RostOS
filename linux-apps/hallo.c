#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <dirent.h>
#include <time.h>
#include <sys/utsname.h>
#include <unistd.h>

int main(int argc, char **argv) {
    printf("Hallo von einem echten Linux-Programm (glibc)!\n");
    struct utsname u; uname(&u);
    printf("uname: %s %s %s\n", u.sysname, u.release, u.machine);
    printf("Argumente: %d", argc);
    for (int i = 1; i < argc; i++) printf(" [%s]", argv[i]);
    printf("\n");
    char *big = malloc(8 * 1024 * 1024);
    memset(big, 7, 8 * 1024 * 1024);
    printf("8 MiB per malloc belegt: %s\n", big[8*1024*1024-1] == 7 ? "ok" : "FEHLER");
    free(big);
    FILE *f = fopen("/linux-test.txt", "w");
    if (f) { fprintf(f, "geschrieben von Linux-glibc auf RostFS\n"); fclose(f); }
    f = fopen("/linux-test.txt", "r");
    char line[128] = {0};
    if (f) { fgets(line, sizeof line, f); fclose(f); printf("Datei gelesen: %s", line); }
    DIR *d = opendir("/");
    if (d) { struct dirent *e; printf("Inhalt von /:"); while ((e = readdir(d))) printf(" %s", e->d_name); printf("\n"); closedir(d); }
    time_t t = time(NULL); struct tm *tm = gmtime(&t);
    printf("Uhrzeit (UTC): %02d:%02d, Jahr %d\n", tm->tm_hour, tm->tm_min, tm->tm_year + 1900);
    char cwd[256]; getcwd(cwd, sizeof cwd); printf("Arbeitsordner: %s, PID %d\n", cwd, getpid());
    return 0;
}

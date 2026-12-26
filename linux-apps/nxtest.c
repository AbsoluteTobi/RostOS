// Prueft den Ausfuehrungsschutz: Code auf dem Stapel darf nicht laufen.
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
int main(void) {
    unsigned char ret[16] = { 0xB8, 42, 0, 0, 0, 0xC3 }; /* mov eax,42; ret */
    printf("1) Code aus ausfuehrbarem Speicher (mmap mit PROT_EXEC): ");
    void *p = mmap(0, 4096, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    memcpy(p, ret, 6);
    printf("%d - erlaubt, richtig\n", ((int (*)(void))p)());
    printf("2) Seite per mprotect auf nur-lesen, dann wieder ausfuehrbar: ");
    mprotect(p, 4096, PROT_READ);
    mprotect(p, 4096, PROT_READ | PROT_EXEC);
    printf("%d - richtig\n", ((int (*)(void))p)());
    printf("3) Code auf dem Stapel - RostOS muss das Programm jetzt stoppen ...\n");
    fflush(stdout);
    int r = ((int (*)(void))ret)();
    printf("FEHLER: Stapel-Code lief (%d), kein Ausfuehrungsschutz!\n", r);
    return 1;
}

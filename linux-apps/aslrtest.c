#include <stdio.h>
#include <stdlib.h>
int g;
int main(void){ int l; void*h=malloc(16); printf("Programm %p  Heap %p  Stapel %p  libc %p\n",(void*)&g,h,(void*)&l,(void*)&printf); return 0; }

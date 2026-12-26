// Test fuer Server-Sockets: wartet auf Port 8080 (oder argv[1]) und beantwortet HTTP-Anfragen
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <poll.h>
#include <arpa/inet.h>
#include <netinet/in.h>
#include <sys/socket.h>

int main(int argc, char **argv) {
    int port = argc > 1 ? atoi(argv[1]) : 8080;
    int n = argc > 2 ? atoi(argv[2]) : 3;
    int s = socket(AF_INET, SOCK_STREAM, 0);
    int one = 1;
    setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    struct sockaddr_in a = {0};
    a.sin_family = AF_INET; a.sin_port = htons(port); a.sin_addr.s_addr = INADDR_ANY;
    if (bind(s, (struct sockaddr *)&a, sizeof a) < 0) { perror("bind"); return 1; }
    if (listen(s, 8) < 0) { perror("listen"); return 1; }
    socklen_t l = sizeof a;
    getsockname(s, (struct sockaddr *)&a, &l);
    printf("wartet auf Port %d\n", ntohs(a.sin_port));
    fflush(stdout);
    for (int k = 0; k < n; k++) {
        struct pollfd p = { s, POLLIN, 0 };
        if (poll(&p, 1, 60000) <= 0) { printf("poll: keine Verbindung\n"); return 1; }
        struct sockaddr_in c; socklen_t cl = sizeof c;
        int fd = accept(s, (struct sockaddr *)&c, &cl);
        if (fd < 0) { perror("accept"); return 1; }
        char buf[2048];
        int r = read(fd, buf, sizeof buf - 1);
        if (r < 0) r = 0;
        buf[r] = 0;
        char *e = strchr(buf, '\r'); if (e) *e = 0;
        printf("Verbindung %d von %s:%d: %s\n", k + 1, inet_ntoa(c.sin_addr), ntohs(c.sin_port), buf);
        fflush(stdout);
        char body[256];
        int bl = snprintf(body, sizeof body, "Hallo von RostOS! Anfrage %d\n", k + 1);
        char out[512];
        int ol = snprintf(out, sizeof out, "HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\nContent-Length: %d\r\n\r\n%s", bl, body);
        write(fd, out, ol);
        close(fd);
    }
    close(s);
    printf("fertig\n");
    return 0;
}

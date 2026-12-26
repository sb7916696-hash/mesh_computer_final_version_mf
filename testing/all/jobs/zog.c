/* The interpreter of "Zog", a language made up for this test: nobody has ever
   listed it, and neither its program nor its .zog files are known to Mesh.
   count A B   counts the primes from A up to B      say TEXT   prints it
   where       says which laptop runs this           keep FILE  saves the count */
#include <stdio.h>
#include <string.h>
#include <windows.h>
int main(int argc, char **argv) {
  char line[256], text[200]; int a, b, count = 0; FILE *f = argc > 1 ? fopen(argv[1], "r") : 0;
  if (!f) { fprintf(stderr, "no zog file\n"); return 2; }
  while (fgets(line, sizeof line, f)) {
    if (sscanf(line, "count %d %d", &a, &b) == 2) { for (int n = a < 2 ? 2 : a; n < b; n++) { int ok = 1; for (int d = 2; (long long)d * d <= n; d++) if (n % d == 0) { ok = 0; break; } count += ok; } printf("primes %d\n", count); }
    else if (sscanf(line, "say %199[^\n]", text) == 1) puts(text);
    else if (sscanf(line, "keep %199s", text) == 1) { FILE *o = fopen(text, "w"); fprintf(o, "%d", count); fclose(o); }
    else if (!strncmp(line, "where", 5)) { char name[256]; DWORD size = 256; GetComputerNameA(name, &size); printf("ran on %s\n", name); }
    fflush(stdout);
  }
  return 0; }

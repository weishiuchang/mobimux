/* Stand-ins for the README screenshots: a pi that writes a transcript receipt and idles, and a
 * Claude Code that shows a permission prompt. Compiled as `pi` or `claude` so the process is named
 * like the agent it stands in for. No agent, model or network is involved. */
#define _POSIX_C_SOURCE 200809L
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

static const char *base(const char *path) {
  const char *slash = strrchr(path, '/');
  return slash ? slash + 1 : path;
}

static void json_text(FILE *f, const char *s) {
  for (; *s; s++) {
    if (*s == '"' || *s == '\\') fputc('\\', f);
    fputc(*s, f);
  }
}

#ifdef __APPLE__
/* `ps -o lstart` in the C locale and UTC, as the pi plugin compares it. */
static void proc_start(FILE *f, pid_t pid) {
  char cmd[128];
  char line[128] = "";
  snprintf(cmd, sizeof(cmd), "LC_ALL=C TZ=UTC ps -o lstart= -p %d", (int)pid);
  FILE *ps = popen(cmd, "r");
  if (ps) {
    if (fgets(line, sizeof(line), ps)) line[strcspn(line, "\r\n")] = '\0';
    pclose(ps);
  }
  char *text = line;
  while (*text == ' ' || *text == '\t') text++;
  char *end = text + strlen(text);
  while (end > text && (end[-1] == ' ' || end[-1] == '\t')) *--end = '\0';
  fprintf(f, "\"%s\"", text);
}
#else
/* Linux: clock ticks since boot, as the plugin reads them. */
static void proc_start(FILE *f, pid_t pid) {
  char path[64];
  char buf[4096];
  snprintf(path, sizeof(path), "/proc/%d/stat", (int)pid);
  FILE *stat = fopen(path, "r");
  if (!stat) {
    fputs("0", f);
    return;
  }
  size_t n = fread(buf, 1, sizeof(buf) - 1, stat);
  fclose(stat);
  buf[n] = '\0';
  char *p = strrchr(buf, ')');
  char *save = NULL;
  char *field = p ? strtok_r(p + 1, " ", &save) : NULL;
  for (int number = 3; field && number < 22; number++) field = strtok_r(NULL, " ", &save);
  fputs(field ? field : "0", f);
}
#endif

static void write_receipt(const char *session) {
  uid_t uid = getuid();
  char run[64];
  char dir[256];
  struct stat st;
  snprintf(run, sizeof(run), "/run/user/%d", (int)uid);
  if (stat(run, &st) == 0 && S_ISDIR(st.st_mode)) snprintf(dir, sizeof(dir), "%s/mobimux-pi", run);
  else snprintf(dir, sizeof(dir), "/tmp/mobimux-%d-pi", (int)uid);
  mkdir(dir, 0700);
  char path[512];
  char tmp[520];
  snprintf(path, sizeof(path), "%s/%d.json", dir, (int)getpid());
  snprintf(tmp, sizeof(tmp), "%s.tmp", path);
  FILE *f = fopen(tmp, "w");
  if (!f) return;
  fprintf(f, "{\"pid\":%d,\"procStart\":", (int)getpid());
  proc_start(f, getpid());
  fputs(",\"sessionFile\":\"", f);
  json_text(f, session);
  fprintf(f, "\",\"status\":\"%s\"}\n", getenv("WORK") ? "working" : "idle");
  fclose(f);
  rename(tmp, path);
}

static void list_models(void) {
  printf("provider  model       context  max-out  thinking  images\n");
  for (int i = 0; i < 1200; i++) printf("acme      model-%04d  128K      32K      yes       no\n", i);
}

static void pi(void) {
  const char *session = getenv("SESSION");
  if (session) write_receipt(session);
  if (getenv("TOOL")) {
    pid_t child = fork();
    if (child == 0) {
      execl("/bin/sleep", "sleep", "3600", (char *)NULL);
      _exit(1);
    }
  }
  printf("\033[2J\033[H");
  printf("────────────────────────────────────────────────────────────\n> \n");
  printf("────────────────────────────────────────────────────────────\n");
  printf("~/project\n↑12k ↓3.1k $0.84 (sub) 31%%/1.0M (auto)");
  fflush(stdout);
  for (;;) sleep(3600);
}

static void claude(void) {
  for (;;) {
    printf("\033[2J\033[H");
    printf(" Bash command\n\n   cargo publish --dry-run\n\n Do you want to proceed?\n");
    printf(" ❯ 1. Yes\n   2. Yes, and don't ask again\n   3. No, and tell Claude what to do differently\n");
    fflush(stdout);
    int c = getchar();
    printf("\033[2J\033[HYou chose %c\n", c == EOF ? '?' : c);
    fflush(stdout);
    sleep(4);
  }
}

int main(int argc, char **argv) {
  if (argc > 1 && strcmp(argv[1], "--list-models") == 0) {
    list_models();
    return 0;
  }
  if (strcmp(base(argv[0]), "claude") == 0) claude();
  else pi();
  return 0;
}
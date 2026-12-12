// The installed signed copy of this supervisor must remain byte-for-byte
// unchanged across ordinary server upgrades. TCC follows the responsible app
// through posix_spawn; exec would discard the identity we need to preserve.
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <signal.h>
#include <spawn.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;
static volatile sig_atomic_t child_pid = 0;

static void forward_signal(int signal_number) {
    int saved_errno = errno;
    if (child_pid > 0) {
        kill((pid_t)child_pid, signal_number);
    }
    errno = saved_errno;
}

static bool is_safe_http_url(const char *url) {
    if (strncmp(url, "http://", 7) != 0 && strncmp(url, "https://", 8) != 0) {
        return false;
    }
    size_t len = strlen(url);
    if (len < 10 || len >= 256) {
        return false;
    }
    for (size_t i = 0; i < len; i++) {
        unsigned char c = (unsigned char)url[i];
        if (c <= 0x20 || c >= 0x7f || c == '"' || c == '\\') {
            return false;
        }
    }
    return true;
}

static bool read_server_url_from_file(const char *record_path, char *out, size_t out_cap) {
    int fd = open(record_path, O_RDONLY | O_NOFOLLOW);
    if (fd < 0) {
        return false;
    }
    char buf[4096];
    ssize_t n = read(fd, buf, sizeof(buf) - 1);
    close(fd);
    if (n <= 0) {
        return false;
    }
    buf[n] = '\0';

    const char *cursor = buf;
    while ((cursor = strstr(cursor, "\"url\"")) != NULL) {
        cursor += 5;
        while (*cursor == ' ' || *cursor == '\t' || *cursor == '\n' || *cursor == '\r') {
            cursor++;
        }
        if (*cursor != ':') {
            continue;
        }
        cursor++;
        while (*cursor == ' ' || *cursor == '\t' || *cursor == '\n' || *cursor == '\r') {
            cursor++;
        }
        if (*cursor != '"') {
            continue;
        }
        cursor++;
        const char *end = strchr(cursor, '"');
        if (end == NULL) {
            return false;
        }
        size_t len = (size_t)(end - cursor);
        if (len == 0 || len >= out_cap) {
            return false;
        }
        memcpy(out, cursor, len);
        out[len] = '\0';
        if (is_safe_http_url(out)) {
            return true;
        }
    }
    return false;
}

static int open_web_ui(void) {
    char url[256] = "http://127.0.0.1:3210";
    char record_path[PATH_MAX];
    const char *data_dir = getenv("AGENA_DATA_DIR");
    const char *home = getenv("HOME");
    if (data_dir != NULL && data_dir[0] == '/') {
        int written = snprintf(record_path, sizeof(record_path), "%s/run/server.json", data_dir);
        if (written > 0 && (size_t)written < sizeof(record_path)) {
            (void)read_server_url_from_file(record_path, url, sizeof(url));
        }
    } else if (home != NULL && home[0] == '/') {
        int written = snprintf(record_path, sizeof(record_path), "%s/agena/run/server.json", home);
        if (written > 0 && (size_t)written < sizeof(record_path)) {
            (void)read_server_url_from_file(record_path, url, sizeof(url));
        }
    }

    char open_bin[] = "/usr/bin/open";
    char *open_argv[] = {open_bin, url, NULL};
    pid_t pid = 0;
    int error = posix_spawn(&pid, open_bin, NULL, NULL, open_argv, environ);
    if (error != 0) {
        fprintf(stderr, "Agena permission host: cannot open Web UI: %s\n", strerror(error));
        return 71;
    }
    int status = 0;
    while (waitpid(pid, &status, 0) < 0) {
        if (errno != EINTR) {
            perror("Agena permission host: waitpid");
            return 71;
        }
    }
    return WIFEXITED(status) ? WEXITSTATUS(status) : 0;
}

int main(int argc, char **argv) {
    int arg_index = 1;
    while (arg_index < argc && strncmp(argv[arg_index], "-psn_", 5) == 0) {
        arg_index++;
    }
    if (arg_index >= argc) {
        // Launched directly from Finder, Spotlight, or Launchpad.
        return open_web_ui();
    }
    if (arg_index + 1 == argc && strcmp(argv[arg_index], "--agena-host-protocol") == 0) {
        puts("2");
        return 0;
    }
    if (argv[arg_index][0] != '/') {
        fprintf(stderr, "Agena permission host requires an absolute server executable.\n"
                        "Run `agena server permissions` for macOS setup.\n");
        return 64;
    }

    // Block shutdown signals until both the child PID and handlers exist, and
    // restore the caller's mask/default handlers inside the spawned server.
    sigset_t signals, previous_mask;
    sigemptyset(&signals);
    sigaddset(&signals, SIGTERM);
    sigaddset(&signals, SIGINT);
    sigaddset(&signals, SIGHUP);
    if (sigprocmask(SIG_BLOCK, &signals, &previous_mask) != 0) {
        perror("Agena permission host: sigprocmask");
        return 71;
    }
    struct sigaction handler = {0};
    handler.sa_handler = forward_signal;
    sigemptyset(&handler.sa_mask);
    if (sigaction(SIGTERM, &handler, NULL) != 0 ||
        sigaction(SIGINT, &handler, NULL) != 0 ||
        sigaction(SIGHUP, &handler, NULL) != 0) {
        perror("Agena permission host: sigaction");
        return 71;
    }

    posix_spawnattr_t attributes;
    int error = posix_spawnattr_init(&attributes);
    if (error != 0) {
        fprintf(stderr, "Agena permission host: %s\n", strerror(error));
        return 71;
    }
    if ((error = posix_spawnattr_setsigmask(&attributes, &previous_mask)) == 0 &&
        (error = posix_spawnattr_setsigdefault(&attributes, &signals)) == 0 &&
        (error = posix_spawnattr_setflags(&attributes,
                     POSIX_SPAWN_SETSIGMASK | POSIX_SPAWN_SETSIGDEF)) == 0) {
        pid_t pid;
        error = posix_spawn(
            &pid, argv[arg_index], NULL, &attributes, &argv[arg_index], environ);
        if (error == 0) {
            child_pid = pid;
        }
    }
    posix_spawnattr_destroy(&attributes);
    if (error != 0) {
        fprintf(stderr, "Agena permission host: cannot start server: %s\n", strerror(error));
        return 71;
    }
    if (sigprocmask(SIG_SETMASK, &previous_mask, NULL) != 0) {
        kill((pid_t)child_pid, SIGKILL);
        perror("Agena permission host: restore signal mask");
        return 71;
    }

    int status;
    while (waitpid((pid_t)child_pid, &status, 0) < 0) {
        if (errno != EINTR) {
            perror("Agena permission host: waitpid");
            return 71;
        }
    }
    child_pid = 0;
    return WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
}

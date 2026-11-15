#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>

int main(int argc, char **argv) {
	if (argc != 3) {
		fputs("usage: minicoredump TIMESTAMP PID\n", stderr);
		return 1;
	}

	time_t timestamp = (time_t) strtoll(argv[1], NULL, 10);
	struct tm local;
	if (!localtime_r(&timestamp, &local)) {
		fputs("invalid timestamp\n", stderr);
		return 1;
	}
	char date[32];
	strftime(date, sizeof(date), "%Y%m%d-%H%M%S", &local);

	char path[128];
	snprintf(path, sizeof(path), "/var/lib/minicoredump/%s.core.%s.XXXXXX",
		 date, argv[2]);
	int fd = mkstemp(path);
	if (fd < 0) {
		perror("mkstemp");
		return 1;
	}

	char buffer[65536];
	for (;;) {
		ssize_t n = read(STDIN_FILENO, buffer, sizeof(buffer));
		if (n < 0) {
			if (errno == EINTR)
				continue;
			perror("read");
			goto fail;
		}
		if (n == 0)
			break;
		for (ssize_t offset = 0; offset < n;) {
			ssize_t written = write(fd, buffer + offset,
						(size_t) (n - offset));
			if (written < 0 && errno == EINTR)
				continue;
			if (written <= 0) {
				perror("write");
				goto fail;
			}
			offset += written;
		}
	}
	if (close(fd) == 0)
		return 0;
	perror("close");
	goto remove_file;

fail:
	if (close(fd) < 0)
		perror("close");
remove_file:
	if (unlink(path) < 0)
		perror("unlink");
	return 1;
}

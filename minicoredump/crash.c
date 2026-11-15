#include <stdio.h>

int main(void) {
	int *p = NULL;
	printf("before crash\n");
	printf("%d\n", *p);
	return 0;
}

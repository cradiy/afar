/* Virtual device producer for the isolated libinput routing regression. */
#include <linux/uinput.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/ioctl.h>

static void check(int result) {
    if (result < 0) {
        perror("uinput helper");
        exit(1);
    }
}

static void emit(int fd, unsigned short code, int value) {
    struct input_event events[2] = {0};
    events[0].type = EV_KEY;
    events[0].code = code;
    events[0].value = value;
    events[1].type = EV_SYN;
    events[1].code = SYN_REPORT;
    if (write(fd, events, sizeof(events)) != (ssize_t)sizeof(events)) {
        perror("uinput write");
        exit(1);
    }
}

int main(void) {
    int fd = open("/dev/uinput", O_WRONLY | O_CLOEXEC);
    check(fd);
    check(ioctl(fd, UI_SET_EVBIT, EV_KEY));
    for (int key = 1; key < 256; ++key) {
        check(ioctl(fd, UI_SET_KEYBIT, key));
    }
    check(ioctl(fd, UI_SET_KEYBIT, BTN_LEFT));
    check(ioctl(fd, UI_SET_EVBIT, EV_REL));
    check(ioctl(fd, UI_SET_RELBIT, REL_X));
    check(ioctl(fd, UI_SET_RELBIT, REL_Y));
    struct uinput_setup setup = {0};
    setup.id.bustype = BUS_USB;
    setup.id.vendor = 0x1234;
    setup.id.product = 1;
    strcpy(setup.name, "QEMU Virtio Input Helper");
    check(ioctl(fd, UI_DEV_SETUP, &setup));
    check(ioctl(fd, UI_DEV_CREATE));
    puts("I");
    fflush(stdout);
    for (int command; (command = getchar()) != EOF;) {
        switch (command) {
            case 'K': emit(fd, KEY_D, 1); break;
            case 'k': emit(fd, KEY_D, 0); break;
            case 'M': emit(fd, BTN_LEFT, 1); break;
            case 'm': emit(fd, BTN_LEFT, 0); break;
            default: return 2;
        }
    }
    check(ioctl(fd, UI_DEV_DESTROY));
    close(fd);
    return 0;
}

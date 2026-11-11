/* Isolated uinput producer for the native touchpad and touchscreen acceptance tests. */
#include <linux/uinput.h>
#include <dirent.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/ioctl.h>

static int device;
static int contacts;
static int tracking = 100;

static void check(int result) {
    if (result < 0) {
        perror("touchpad helper");
        exit(1);
    }
}

static void event(unsigned short type, unsigned short code, int value) {
    struct input_event item = {0};
    item.type = type;
    item.code = code;
    item.value = value;
    if (write(device, &item, sizeof(item)) != (ssize_t)sizeof(item)) {
        perror("touchpad event write");
        exit(1);
    }
}

static void axis(unsigned short code, int min, int max, int resolution) {
    check(ioctl(device, UI_SET_ABSBIT, code));
    struct uinput_abs_setup setup = {0};
    setup.code = code;
    setup.absinfo.minimum = min;
    setup.absinfo.maximum = max;
    setup.absinfo.resolution = resolution;
    check(ioctl(device, UI_ABS_SETUP, &setup));
}

static void frame(int count, int offset, int spread) {
    int down = contacts == 0;
    for (int slot = 0; slot < count; ++slot) {
        event(EV_ABS, ABS_MT_SLOT, slot);
        if (down) event(EV_ABS, ABS_MT_TRACKING_ID, tracking++);
        int x = count == 2 ? (slot == 0 ? 3500 - spread : 4500 + spread) : 3000 + slot * 800;
        event(EV_ABS, ABS_MT_POSITION_X, x + offset);
        event(EV_ABS, ABS_MT_POSITION_Y, 2000);
    }
    event(EV_ABS, ABS_X, 4000 + offset);
    event(EV_ABS, ABS_Y, 2000);
    event(EV_KEY, BTN_TOUCH, 1);
    event(EV_KEY, BTN_TOOL_FINGER, count == 1);
    event(EV_KEY, BTN_TOOL_DOUBLETAP, count == 2);
    event(EV_KEY, BTN_TOOL_TRIPLETAP, count == 3);
    event(EV_SYN, SYN_REPORT, 0);
    contacts = count;
}

static void lift(void) {
    for (int slot = 0; slot < contacts; ++slot) {
        event(EV_ABS, ABS_MT_SLOT, slot);
        event(EV_ABS, ABS_MT_TRACKING_ID, -1);
    }
    event(EV_KEY, BTN_TOUCH, 0);
    event(EV_KEY, BTN_TOOL_FINGER, 0);
    event(EV_KEY, BTN_TOOL_DOUBLETAP, 0);
    event(EV_KEY, BTN_TOOL_TRIPLETAP, 0);
    event(EV_SYN, SYN_REPORT, 0);
    contacts = 0;
    usleep(40000);
}

static int screen_active[3];
static void screen_event(int slot, int x, int y, int up) {
    event(EV_ABS, ABS_MT_SLOT, slot);
    if (up) {
        event(EV_ABS, ABS_MT_TRACKING_ID, -1);
        screen_active[slot] = 0;
    } else {
        if (!screen_active[slot]) event(EV_ABS, ABS_MT_TRACKING_ID, tracking++);
        screen_active[slot] = 1;
        event(EV_ABS, ABS_MT_POSITION_X, x);
        event(EV_ABS, ABS_MT_POSITION_Y, y);
        event(EV_ABS, ABS_X, x);
        event(EV_ABS, ABS_Y, y);
    }
    event(EV_KEY, BTN_TOUCH, screen_active[0] || screen_active[1] || screen_active[2]);
    event(EV_SYN, SYN_REPORT, 0);
}

int main(int argc, char **argv) {
    int screen = argc == 2 && strcmp(argv[1], "touchscreen") == 0;
    if (argc != 1 && !screen) return 2;
    device = open("/dev/uinput", O_WRONLY | O_CLOEXEC);
    check(device);
    check(ioctl(device, UI_SET_EVBIT, EV_KEY));
    check(ioctl(device, UI_SET_KEYBIT, BTN_TOUCH));
    if (screen) {
        check(ioctl(device, UI_SET_PROPBIT, INPUT_PROP_DIRECT));
    } else {
        check(ioctl(device, UI_SET_KEYBIT, BTN_LEFT));
        check(ioctl(device, UI_SET_KEYBIT, BTN_TOOL_FINGER));
        check(ioctl(device, UI_SET_KEYBIT, BTN_TOOL_DOUBLETAP));
        check(ioctl(device, UI_SET_KEYBIT, BTN_TOOL_TRIPLETAP));
        check(ioctl(device, UI_SET_PROPBIT, INPUT_PROP_POINTER));
        check(ioctl(device, UI_SET_PROPBIT, INPUT_PROP_BUTTONPAD));
    }
    check(ioctl(device, UI_SET_EVBIT, EV_ABS));
    axis(ABS_X, 0, 10000, 100);
    axis(ABS_Y, 0, 6000, 100);
    axis(ABS_MT_SLOT, 0, 2, 0);
    axis(ABS_MT_TRACKING_ID, 0, 65535, 0);
    axis(ABS_MT_POSITION_X, 0, 10000, 100);
    axis(ABS_MT_POSITION_Y, 0, 6000, 100);
    struct uinput_setup setup = {0};
    setup.id.bustype = BUS_USB;
    setup.id.vendor = 0x1234;
    setup.id.product = 2;
    strcpy(setup.name, screen ? "Elara isolated touchscreen" : "Elara isolated touchpad");
    check(ioctl(device, UI_DEV_SETUP, &setup));
    check(ioctl(device, UI_DEV_CREATE));
    char name[64] = {0};
    check(ioctl(device, UI_GET_SYSNAME(sizeof(name)), name));
    char path[128];
    snprintf(path, sizeof(path), "/sys/devices/virtual/input/%s", name);
    DIR *directory = opendir(path);
    if (!directory) { perror("touchpad sysfs"); return 1; }
    struct dirent *entry;
    int found = 0;
    while ((entry = readdir(directory))) {
        if (strncmp(entry->d_name, "event", 5) == 0) {
            printf("/dev/input/%s\n", entry->d_name);
            found = 1;
            break;
        }
    }
    closedir(directory);
    if (!found) { fputs("touchpad evdev node missing\n", stderr); return 1; }
    fflush(stdout);
    for (int command; (command = getchar()) != EOF;) {
        if (screen) {
            switch (command) {
                case 'D': screen_event(0, 5000, 3000, 0); break;
                case 'M': screen_event(0, 7500, 5000, 0); break;
                case 'R': screen_event(0, 5000, 3000, 0); break;
                case 'F': screen_event(0, 5800, 3000, 0); break;
                case 'E': screen_event(0, 10000, 6000, 0); break;
                case 'C': screen_event(0, 5400, 3320, 0); break;
                case 'U': screen_event(0, 0, 0, 1); break;
                default: return 2;
            }
            continue;
        }
        switch (command) {
            case 'T': frame(1, 0, 0); usleep(30000); lift(); break;
            case 'A':
                frame(1, 0, 0); usleep(30000); lift(); usleep(50000);
                frame(1, 0, 0); usleep(30000);
                for (int step = 1; step <= 12; ++step) { frame(1, step * 40, 0); usleep(12000); }
                break;
            case 'R':
                for (int step = 11; step >= 0; --step) { frame(1, step * 40, 0); usleep(12000); }
                break;
            case 'U': lift(); break;
            case 'B': frame(3, 0, 0); break;
            case 'H': frame(3, 0, 0); usleep(500000); lift(); break;
            case 'S':
                frame(3, 0, 0);
                usleep(30000);
                for (int step = 1; step <= 12; ++step) { frame(3, step * 100, 0); usleep(12000); }
                lift();
                break;
            case 'P':
                frame(2, 0, 0);
                usleep(30000);
                for (int step = 1; step <= 12; ++step) { frame(2, 0, step * 100); usleep(12000); }
                lift();
                break;
            default: return 2;
        }
    }
    check(ioctl(device, UI_DEV_DESTROY));
    close(device);
    return 0;
}

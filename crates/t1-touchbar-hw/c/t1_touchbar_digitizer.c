#define _GNU_SOURCE

#include "t1_touchbar_digitizer.h"

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/hidraw.h>
#include <linux/input.h>
#include <stdbool.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <unistd.h>

#define T1_USB_VENDOR UINT16_C(0x05ac)
#define T1_USB_PRODUCT UINT16_C(0x8600)
#define T1_DIGITIZER_DESCRIPTOR_SIZE 782

/*
 * T2 Macs (MacBookPro15,x and 16,x): the same Touch Bar digitizer sits behind
 * the T2 and is parsed by hid-multitouch. It is read through evdev and turned
 * back into the T1 52-byte report, so every layer above stays unchanged.
 */
#define T2_TOUCHPAD_NAME "Apple Inc. Touch Bar Display Touchpad"
#define T2_INPUT_MAJOR 13U
#define T2_SLOT_COUNT 10
#define T2_RAW_X_MAX 32767
#define T2_RAW_Y_MAX 127
#define T2_SLOT_SIZE 4U
#define T2_TIP 0x10U
#define T2_IN_RANGE 0x20U

struct t2_touch_state {
	int ready;
	int dropping;
	int slot;
	int x_max;
	int y_max;
	int tracking[T2_SLOT_COUNT];
	int x[T2_SLOT_COUNT];
	int y[T2_SLOT_COUNT];
};

static struct t2_touch_state t2_touch;

static int digitizer_identity_matches(unsigned int bus, unsigned int vendor,
				      unsigned int product,
				      int descriptor_size)
{
	return bus == BUS_USB && vendor == T1_USB_VENDOR &&
	       product == T1_USB_PRODUCT &&
	       descriptor_size == T1_DIGITIZER_DESCRIPTOR_SIZE;
}

static enum t1_touchbar_io_status validate_digitizer(int descriptor)
{
	struct stat metadata;
	struct hidraw_devinfo identity;
	int descriptor_size = 0;

	memset(&identity, 0, sizeof(identity));
	if (fstat(descriptor, &metadata) != 0)
		return T1_TOUCHBAR_IO_ERROR_IO;
	if (!S_ISCHR(metadata.st_mode))
		return T1_TOUCHBAR_IO_ERROR_TYPE;
	if (ioctl(descriptor, HIDIOCGRAWINFO, &identity) != 0 ||
	    ioctl(descriptor, HIDIOCGRDESCSIZE, &descriptor_size) != 0)
		return T1_TOUCHBAR_IO_ERROR_IDENTITY;
	if (!digitizer_identity_matches(identity.bustype,
					(uint16_t)identity.vendor,
					(uint16_t)identity.product,
					descriptor_size))
		return T1_TOUCHBAR_IO_ERROR_IDENTITY;
	return T1_TOUCHBAR_IO_OK;
}

static int t2_bit_is_set(const unsigned long *bits, unsigned int bit)
{
	const unsigned int width = sizeof(unsigned long) * 8U;

	return (bits[bit / width] & (1UL << (bit % width))) != 0;
}

static int t2_axis_maximum(int descriptor, unsigned int axis, int *maximum)
{
	struct input_absinfo info;

	memset(&info, 0, sizeof(info));
	if (ioctl(descriptor, EVIOCGABS(axis), &info) != 0 ||
	    info.maximum <= info.minimum || info.minimum != 0)
		return 0;
	*maximum = info.maximum;
	return 1;
}

static void t2_touch_reset(void)
{
	int index;

	t2_touch.dropping = 0;
	t2_touch.slot = 0;
	for (index = 0; index < T2_SLOT_COUNT; ++index) {
		t2_touch.tracking[index] = -1;
		t2_touch.x[index] = 0;
		t2_touch.y[index] = 0;
	}
}

static enum t1_touchbar_io_status validate_t2_touchpad(int descriptor)
{
	struct stat metadata;
	struct input_id identity;
	char name[128];
	unsigned long abs_bits[(ABS_MAX / (sizeof(unsigned long) * 8U)) + 1U];
	int name_length;
	int x_max;
	int y_max;

	memset(&identity, 0, sizeof(identity));
	memset(name, 0, sizeof(name));
	memset(abs_bits, 0, sizeof(abs_bits));
	if (fstat(descriptor, &metadata) != 0)
		return T1_TOUCHBAR_IO_ERROR_IO;
	if (!S_ISCHR(metadata.st_mode) ||
	    major(metadata.st_rdev) != T2_INPUT_MAJOR)
		return T1_TOUCHBAR_IO_ERROR_TYPE;
	name_length = ioctl(descriptor, EVIOCGNAME(sizeof(name)), name);
	if (name_length <= 0 || (size_t)name_length >= sizeof(name) ||
	    ioctl(descriptor, EVIOCGID, &identity) != 0 ||
	    ioctl(descriptor, EVIOCGBIT(EV_ABS, sizeof(abs_bits)), abs_bits) < 0)
		return T1_TOUCHBAR_IO_ERROR_IDENTITY;
	name[sizeof(name) - 1U] = '\0';
	if (strcmp(name, T2_TOUCHPAD_NAME) != 0 || identity.bustype != BUS_USB ||
	    identity.vendor != T1_USB_VENDOR ||
	    !t2_bit_is_set(abs_bits, ABS_MT_SLOT) ||
	    !t2_bit_is_set(abs_bits, ABS_MT_TRACKING_ID) ||
	    !t2_bit_is_set(abs_bits, ABS_MT_POSITION_X) ||
	    !t2_bit_is_set(abs_bits, ABS_MT_POSITION_Y) ||
	    !t2_axis_maximum(descriptor, ABS_MT_POSITION_X, &x_max) ||
	    !t2_axis_maximum(descriptor, ABS_MT_POSITION_Y, &y_max))
		return T1_TOUCHBAR_IO_ERROR_IDENTITY;
	t2_touch.x_max = x_max;
	t2_touch.y_max = y_max;
	t2_touch_reset();
	t2_touch.ready = 1;
	return T1_TOUCHBAR_IO_OK;
}

static enum t1_touchbar_io_status open_t2_touchpad(int *descriptor)
{
	DIR *directory;
	struct dirent *entry;
	int directory_descriptor;
	int selected = -1;
	enum t1_touchbar_io_status failure = T1_TOUCHBAR_IO_ERROR_DISCOVERY;

	directory = opendir("/dev/input");
	if (directory == NULL)
		return T1_TOUCHBAR_IO_ERROR_DISCOVERY;
	directory_descriptor = dirfd(directory);
	for (;;) {
		int candidate;

		errno = 0;
		entry = readdir(directory);
		if (entry == NULL)
			break;
		if (!t1_touchbar_indexed_name(entry->d_name, "event"))
			continue;
		candidate = openat(directory_descriptor, entry->d_name,
				   O_RDONLY | O_NONBLOCK | O_CLOEXEC | O_NOFOLLOW);
		if (candidate < 0) {
			failure = T1_TOUCHBAR_IO_ERROR_OPEN;
			continue;
		}
		if (validate_t2_touchpad(candidate) != T1_TOUCHBAR_IO_OK) {
			(void)close(candidate);
			continue;
		}
		if (selected >= 0) {
			(void)close(candidate);
			(void)close(selected);
			(void)closedir(directory);
			return T1_TOUCHBAR_IO_ERROR_AMBIGUOUS;
		}
		selected = candidate;
	}
	if (closedir(directory) != 0) {
		if (selected >= 0)
			(void)close(selected);
		return T1_TOUCHBAR_IO_ERROR_IO;
	}
	if (selected < 0)
		return failure;
	*descriptor = selected;
	return T1_TOUCHBAR_IO_OK;
}

static int t2_scale(int value, int maximum, int target)
{
	long scaled;

	if (value <= 0 || maximum <= 0)
		return 0;
	if (value >= maximum)
		return target;
	scaled = ((long)value * target + maximum / 2) / maximum;
	return (int)scaled;
}

static void t2_build_report(uint8_t report[T1_TOUCHBAR_DIGITIZER_REPORT_SIZE])
{
	int index;

	memset(report, 0, T1_TOUCHBAR_DIGITIZER_REPORT_SIZE);
	for (index = 0; index < T2_SLOT_COUNT; ++index) {
		uint8_t *slot = report + (size_t)index * T2_SLOT_SIZE;
		int x;

		if (t2_touch.tracking[index] < 0)
			continue;
		x = t2_scale(t2_touch.x[index], t2_touch.x_max, T2_RAW_X_MAX);
		slot[0] = (uint8_t)((unsigned int)index | T2_TIP | T2_IN_RANGE);
		slot[1] = (uint8_t)(x & 0xff);
		slot[2] = (uint8_t)((x >> 8) & 0xff);
		slot[3] = (uint8_t)t2_scale(t2_touch.y[index], t2_touch.y_max,
					    T2_RAW_Y_MAX);
	}
}

/* After SYN_DROPPED: reload every slot from the kernel's own MT state. */
static enum t1_touchbar_io_status t2_resync(int descriptor)
{
	static const unsigned int codes[] = {
		ABS_MT_TRACKING_ID, ABS_MT_POSITION_X, ABS_MT_POSITION_Y
	};
	struct {
		uint32_t code;
		int32_t values[T2_SLOT_COUNT];
	} slots;
	struct input_absinfo slot_info;
	size_t code_index;
	int index;

	for (code_index = 0; code_index < sizeof(codes) / sizeof(codes[0]);
	     ++code_index) {
		memset(&slots, 0, sizeof(slots));
		slots.code = codes[code_index];
		if (ioctl(descriptor, EVIOCGMTSLOTS(sizeof(slots)), &slots) < 0)
			return T1_TOUCHBAR_IO_ERROR_IO;
		for (index = 0; index < T2_SLOT_COUNT; ++index) {
			if (codes[code_index] == ABS_MT_TRACKING_ID)
				t2_touch.tracking[index] = slots.values[index];
			else if (codes[code_index] == ABS_MT_POSITION_X)
				t2_touch.x[index] = slots.values[index];
			else
				t2_touch.y[index] = slots.values[index];
		}
	}
	memset(&slot_info, 0, sizeof(slot_info));
	if (ioctl(descriptor, EVIOCGABS(ABS_MT_SLOT), &slot_info) == 0)
		t2_touch.slot = slot_info.value;
	t2_touch.dropping = 0;
	return T1_TOUCHBAR_IO_OK;
}

static int t2_descriptor(int descriptor)
{
	struct stat metadata;

	return t2_touch.ready && fstat(descriptor, &metadata) == 0 &&
	       S_ISCHR(metadata.st_mode) &&
	       major(metadata.st_rdev) == T2_INPUT_MAJOR;
}

/* Reads events one at a time so nothing past a SYN_REPORT is consumed. */
static enum t1_touchbar_io_status t2_read(
	int descriptor, uint8_t report[T1_TOUCHBAR_DIGITIZER_REPORT_SIZE])
{
	struct input_event event;
	ssize_t count;

	for (;;) {
		do {
			count = read(descriptor, &event, sizeof(event));
		} while (count < 0 && errno == EINTR);
		if (count < 0 && (errno == EAGAIN || errno == EWOULDBLOCK))
			return T1_TOUCHBAR_IO_IDLE;
		if (count < 0)
			return T1_TOUCHBAR_IO_ERROR_IO;
		if (count == 0)
			return T1_TOUCHBAR_IO_ERROR_CLOSED;
		if ((size_t)count != sizeof(event))
			return T1_TOUCHBAR_IO_ERROR_PROTOCOL;
		if (event.type == EV_SYN && event.code == SYN_DROPPED) {
			t2_touch.dropping = 1;
			continue;
		}
		if (event.type == EV_SYN && event.code == SYN_REPORT) {
			if (t2_touch.dropping &&
			    t2_resync(descriptor) != T1_TOUCHBAR_IO_OK)
				return T1_TOUCHBAR_IO_ERROR_IO;
			t2_build_report(report);
			return T1_TOUCHBAR_IO_OK;
		}
		if (t2_touch.dropping || event.type != EV_ABS)
			continue;
		if (event.code == ABS_MT_SLOT) {
			t2_touch.slot = event.value;
			continue;
		}
		if (t2_touch.slot < 0 || t2_touch.slot >= T2_SLOT_COUNT)
			continue;
		if (event.code == ABS_MT_TRACKING_ID)
			t2_touch.tracking[t2_touch.slot] = event.value;
		else if (event.code == ABS_MT_POSITION_X)
			t2_touch.x[t2_touch.slot] = event.value;
		else if (event.code == ABS_MT_POSITION_Y)
			t2_touch.y[t2_touch.slot] = event.value;
	}
}

enum t1_touchbar_io_status t1_touchbar_digitizer_open(int *descriptor)
{
	DIR *directory;
	struct dirent *entry;
	int directory_descriptor;
	int selected = -1;
	enum t1_touchbar_io_status failure = T1_TOUCHBAR_IO_ERROR_DISCOVERY;

	if (descriptor == NULL)
		return T1_TOUCHBAR_IO_ERROR_ARGUMENT;
	*descriptor = -1;
	directory = opendir("/dev");
	if (directory == NULL)
		return T1_TOUCHBAR_IO_ERROR_DISCOVERY;
	directory_descriptor = dirfd(directory);
	for (;;) {
		int candidate;
		enum t1_touchbar_io_status status;

		errno = 0;
		entry = readdir(directory);
		if (entry == NULL)
			break;
		if (!t1_touchbar_indexed_name(entry->d_name, "hidraw"))
			continue;
		candidate = openat(directory_descriptor, entry->d_name,
				   O_RDONLY | O_NONBLOCK | O_CLOEXEC | O_NOFOLLOW);
		if (candidate < 0) {
			failure = T1_TOUCHBAR_IO_ERROR_OPEN;
			continue;
		}
		status = validate_digitizer(candidate);
		if (status != T1_TOUCHBAR_IO_OK) {
			(void)close(candidate);
			continue;
		}
		if (selected >= 0) {
			(void)close(candidate);
			(void)close(selected);
			(void)closedir(directory);
			return T1_TOUCHBAR_IO_ERROR_AMBIGUOUS;
		}
		selected = candidate;
	}
	if (errno != 0) {
		if (selected >= 0)
			(void)close(selected);
		failure = T1_TOUCHBAR_IO_ERROR_DISCOVERY;
	}
	if (closedir(directory) != 0) {
		if (selected >= 0)
			(void)close(selected);
		return T1_TOUCHBAR_IO_ERROR_IO;
	}
	if (selected < 0) {
		if (open_t2_touchpad(descriptor) == T1_TOUCHBAR_IO_OK)
			return T1_TOUCHBAR_IO_OK;
		return failure;
	}
	*descriptor = selected;
	return T1_TOUCHBAR_IO_OK;
}

enum t1_touchbar_io_status t1_touchbar_digitizer_read(
	int descriptor, unsigned int timeout_ms,
	uint8_t report[T1_TOUCHBAR_DIGITIZER_REPORT_SIZE])
{
	uint8_t raw[T1_TOUCHBAR_DIGITIZER_REPORT_SIZE + 1U];
	ssize_t count;
	int ready;
	enum t1_touchbar_io_status status;

	if (descriptor < 0 || report == NULL)
		return T1_TOUCHBAR_IO_ERROR_ARGUMENT;
	status = t1_touchbar_wait_readable(descriptor, timeout_ms, &ready);
	if (status != T1_TOUCHBAR_IO_OK)
		return status;
	if (!ready)
		return T1_TOUCHBAR_IO_ERROR_IO;
	if (t2_descriptor(descriptor))
		return t2_read(descriptor, report);
	do {
		count = read(descriptor, raw, sizeof(raw));
	} while (count < 0 && errno == EINTR);
	if (count < 0 && (errno == EAGAIN || errno == EWOULDBLOCK))
		return T1_TOUCHBAR_IO_IDLE;
	if (count < 0)
		return T1_TOUCHBAR_IO_ERROR_IO;
	if (count == 0)
		return T1_TOUCHBAR_IO_ERROR_CLOSED;
	if ((size_t)count == T1_TOUCHBAR_DIGITIZER_REPORT_SIZE) {
		memcpy(report, raw, T1_TOUCHBAR_DIGITIZER_REPORT_SIZE);
		return T1_TOUCHBAR_IO_OK;
	}
	if ((size_t)count == T1_TOUCHBAR_DIGITIZER_REPORT_SIZE + 1U) {
		memcpy(report, raw + 1, T1_TOUCHBAR_DIGITIZER_REPORT_SIZE);
		return T1_TOUCHBAR_IO_OK;
	}
	return T1_TOUCHBAR_IO_ERROR_PROTOCOL;
}

#ifdef T1_TOUCHBAR_TESTING
int t1_touchbar_digitizer_test_identity(
	unsigned int bus, unsigned int vendor, unsigned int product,
	int descriptor_size)
{
	return digitizer_identity_matches(bus, vendor, product,
					   descriptor_size);
}
#endif

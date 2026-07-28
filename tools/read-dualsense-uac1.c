// SPDX-License-Identifier: MIT
// Read-only USB Audio Class control capture for a native USB DualSense.

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/usbdevice_fs.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

#define SONY_VENDOR_ID 0x054c
#define DUALSENSE_PRODUCT_ID 0x0ce6

#define USB_DIR_IN 0x80
#define USB_TYPE_STANDARD 0x00
#define USB_TYPE_CLASS 0x20
#define USB_RECIP_DEVICE 0x00
#define USB_RECIP_INTERFACE 0x01
#define USB_REQ_GET_DESCRIPTOR 0x06
#define USB_DT_DEVICE 0x01

#define UAC_GET_CUR 0x81
#define UAC_GET_MIN 0x82
#define UAC_GET_MAX 0x83
#define UAC_GET_RES 0x84
#define UAC_FU_MUTE 0x01
#define UAC_FU_VOLUME 0x02

#define PLAYBACK_FEATURE_UNIT 2
#define CAPTURE_FEATURE_UNIT 5
#define AUDIO_CONTROL_INTERFACE 0

struct query {
	const char *path;
	uint8_t unit;
	uint8_t selector;
	uint8_t request;
	uint16_t length;
};

static int control_read(int fd, uint8_t request_type, uint8_t request,
		uint16_t value, uint16_t index, void *data, uint16_t length)
{
	struct usbdevfs_ctrltransfer transfer = {
		.bRequestType = request_type,
		.bRequest = request,
		.wValue = value,
		.wIndex = index,
		.wLength = length,
		.timeout = 1000,
		.data = data,
	};

	return ioctl(fd, USBDEVFS_CONTROL, &transfer);
}

static uint16_t get_le16(const uint8_t *bytes)
{
	return (uint16_t)bytes[0] | (uint16_t)bytes[1] << 8;
}

static int verify_identity(int fd)
{
	uint8_t descriptor[18] = { 0 };
	int result;

	result = control_read(fd,
		USB_DIR_IN | USB_TYPE_STANDARD | USB_RECIP_DEVICE,
		USB_REQ_GET_DESCRIPTOR, USB_DT_DEVICE << 8, 0,
		descriptor, sizeof(descriptor));
	if (result != (int)sizeof(descriptor)) {
		fprintf(stderr, "device descriptor read returned %d: %s\n",
			result, result < 0 ? strerror(errno) : "short response");
		return -1;
	}
	if (get_le16(&descriptor[8]) != SONY_VENDOR_ID ||
		get_le16(&descriptor[10]) != DUALSENSE_PRODUCT_ID) {
		fprintf(stderr, "refusing non-DualSense device %04x:%04x\n",
			get_le16(&descriptor[8]), get_le16(&descriptor[10]));
		return -1;
	}

	printf("identity\tvid\t0x%04x\n", get_le16(&descriptor[8]));
	printf("identity\tpid\t0x%04x\n", get_le16(&descriptor[10]));
	printf("identity\tbcd_device\t0x%04x\n", get_le16(&descriptor[12]));
	return 0;
}

static int run_query(int fd, const struct query *query)
{
	uint8_t data[2] = { 0 };
	uint16_t value = (uint16_t)query->selector << 8;
	uint16_t index = (uint16_t)query->unit << 8 |
		AUDIO_CONTROL_INTERFACE;
	int result;

	result = control_read(fd,
		USB_DIR_IN | USB_TYPE_CLASS | USB_RECIP_INTERFACE,
		query->request, value, index, data, query->length);
	if (result != query->length) {
		fprintf(stderr, "%s returned %d: %s\n", query->path, result,
			result < 0 ? strerror(errno) : "short response");
		return -1;
	}

	if (query->length == 1) {
		printf("%s\t0x%02x\t%u\n", query->path, data[0], data[0]);
	} else {
		int16_t signed_value = (int16_t)get_le16(data);

		printf("%s\t0x%04x\t%d\n", query->path,
			get_le16(data), signed_value);
	}
	return 0;
}

int main(int argc, char **argv)
{
	static const struct query queries[] = {
		{ "playback.mute.cur", PLAYBACK_FEATURE_UNIT, UAC_FU_MUTE,
			UAC_GET_CUR, 1 },
		{ "playback.volume.cur", PLAYBACK_FEATURE_UNIT, UAC_FU_VOLUME,
			UAC_GET_CUR, 2 },
		{ "playback.volume.min", PLAYBACK_FEATURE_UNIT, UAC_FU_VOLUME,
			UAC_GET_MIN, 2 },
		{ "playback.volume.max", PLAYBACK_FEATURE_UNIT, UAC_FU_VOLUME,
			UAC_GET_MAX, 2 },
		{ "playback.volume.res", PLAYBACK_FEATURE_UNIT, UAC_FU_VOLUME,
			UAC_GET_RES, 2 },
		{ "capture.mute.cur", CAPTURE_FEATURE_UNIT, UAC_FU_MUTE,
			UAC_GET_CUR, 1 },
		{ "capture.volume.cur", CAPTURE_FEATURE_UNIT, UAC_FU_VOLUME,
			UAC_GET_CUR, 2 },
		{ "capture.volume.min", CAPTURE_FEATURE_UNIT, UAC_FU_VOLUME,
			UAC_GET_MIN, 2 },
		{ "capture.volume.max", CAPTURE_FEATURE_UNIT, UAC_FU_VOLUME,
			UAC_GET_MAX, 2 },
		{ "capture.volume.res", CAPTURE_FEATURE_UNIT, UAC_FU_VOLUME,
			UAC_GET_RES, 2 },
	};
	int failed = 0;
	int fd;

	if (argc != 2) {
		fprintf(stderr, "usage: %s /dev/bus/usb/BBB/DDD\n", argv[0]);
		return 2;
	}

	fd = open(argv[1], O_RDWR | O_CLOEXEC);
	if (fd < 0) {
		fprintf(stderr, "cannot open %s: %s\n", argv[1], strerror(errno));
		return 1;
	}
	if (verify_identity(fd) < 0) {
		close(fd);
		return 1;
	}

	for (size_t index = 0; index < sizeof(queries) / sizeof(queries[0]);
			index++) {
		if (run_query(fd, &queries[index]) < 0)
			failed = 1;
	}

	close(fd);
	return failed;
}

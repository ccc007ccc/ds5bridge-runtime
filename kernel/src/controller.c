// SPDX-License-Identifier: GPL-2.0+
/*
 * controller.c -- ds5bridge virtual USB host and device controller.
 *
 * Derived from drivers/usb/gadget/udc/dummy_hcd.c in Linux v6.16.12,
 * commit d997d33eb340e2add100eac1222e107cc1396e76. See kernel/UPSTREAM.md
 * for the exact source hash and the maintained differences.
 *
 * Upstream maintainer: Alan Stern <stern@rowland.harvard.edu>
 *
 * Copyright (C) 2003 David Brownell
 * Copyright (C) 2003-2005 Alan Stern
 */


/*
 * This exposes a device side "USB gadget" API, driven by requests to a
 * Linux-USB host controller driver.  USB traffic is simulated; there's
 * no need for USB hardware.  Use this with two other drivers:
 *
 *  - Gadget driver, responding to requests (device);
 *  - Host-side device driver, as already familiar in Linux.
 *
 * Having this all in one kernel can help some stages of development,
 * bypassing some hardware (and driver) issues.  UML could help too.
 *
 * Stage 7 includes simultaneous high-speed periodic transfers, transactional
 * bandwidth admission and qualified teardown/reprobe and power recovery.
 */

#include <linux/module.h>
#include <linux/kernel.h>
#include <linux/delay.h>
#include <linux/ioport.h>
#include <linux/slab.h>
#include <linux/string_choices.h>
#include <linux/errno.h>
#include <linux/init.h>
#include <linux/hrtimer.h>
#include <linux/list.h>
#include <linux/math64.h>
#include <linux/interrupt.h>
#include <linux/platform_device.h>
#include <linux/usb.h>
#include <linux/usb/gadget.h>
#include <linux/usb/hcd.h>
#include <linux/scatterlist.h>

#include <asm/byteorder.h>
#include <linux/io.h>
#include <asm/irq.h>
#include <linux/unaligned.h>

#include "ds5bridge_vhci.h"
#include "internal.h"

#define DRIVER_DESC	"ds5bridge virtual USB host+gadget controller"
#define DRIVER_VERSION	DS5BRIDGE_VHCI_MODULE_VERSION

#define POWER_BUDGET	500	/* in mA; use 8 for low-power port testing */
#define POWER_BUDGET_3	900	/* in mA */

#define DS5BRIDGE_UFRAME_NSECS		125000
#define DS5BRIDGE_PERIODIC_EP_COUNT	32
#define DS5BRIDGE_HS_PERIODIC_BUDGET_NS	100000
#define DS5BRIDGE_FS_PERIODIC_BUDGET_NS	900000

static const char	driver_name[] = "ds5bridge-vhci-hcd";
static const char	driver_desc[] = DRIVER_DESC;

static const char	gadget_name[] = "ds5bridge-vhci-udc";

struct ds5bridge_hcd_module_parameters {
	bool is_super_speed;
	bool is_high_speed;
	unsigned int num;
};

static const struct ds5bridge_hcd_module_parameters mod_data = {
	.is_super_speed = false,
	.is_high_speed = true,
	.num = 1,
};

static unsigned int pending_init_fail_step;

static const char *ds5bridge_failpoint_name(enum ds5bridge_init_failpoint step)
{
	switch (step) {
	case DS5BRIDGE_FAIL_HCD_PLATFORM_ALLOC:
		return "hcd-platform-alloc";
	case DS5BRIDGE_FAIL_UDC_PLATFORM_ALLOC:
		return "udc-platform-alloc";
	case DS5BRIDGE_FAIL_CONTROLLER_ALLOC:
		return "controller-alloc";
	case DS5BRIDGE_FAIL_HCD_PLATFORM_DATA:
		return "hcd-platform-data";
	case DS5BRIDGE_FAIL_UDC_PLATFORM_DATA:
		return "udc-platform-data";
	case DS5BRIDGE_FAIL_HCD_DRIVER_REGISTER:
		return "hcd-driver-register";
	case DS5BRIDGE_FAIL_UDC_DRIVER_REGISTER:
		return "udc-driver-register";
	case DS5BRIDGE_FAIL_HCD_DEVICE_ADD:
		return "hcd-device-add";
	case DS5BRIDGE_FAIL_HCD_ALLOC:
		return "hcd-alloc";
	case DS5BRIDGE_FAIL_HCD_ADD:
		return "hcd-add";
	case DS5BRIDGE_FAIL_UDC_DEVICE_ADD:
		return "udc-device-add";
	case DS5BRIDGE_FAIL_UDC_ADD:
		return "udc-add";
	case DS5BRIDGE_FAIL_UDC_SYSFS_ADD:
		return "udc-sysfs-add";
	case DS5BRIDGE_FAIL_UDC_CONNECT_READY_SYSFS_ADD:
		return "udc-connect-ready-sysfs-add";
	case DS5BRIDGE_FAIL_NONE:
	default:
		break;
	}

	return "unknown";
}

static bool ds5bridge_should_fail(enum ds5bridge_init_failpoint step)
{
	if (READ_ONCE(pending_init_fail_step) != step)
		return false;

	WRITE_ONCE(pending_init_fail_step, DS5BRIDGE_FAIL_NONE);
	pr_info("ds5bridge_vhci: injecting initialization failure %u (%s)\n",
		step, ds5bridge_failpoint_name(step));
	return true;
}
/*-------------------------------------------------------------------------*/

/* gadget side driver data structures */
struct ds5bridge_ep {
	struct list_head		queue;
	unsigned long			last_io;	/* jiffies timestamp */
	struct usb_gadget		*gadget;
	const struct usb_endpoint_descriptor *desc;
	struct usb_ep			ep;
	unsigned			halted:1;
	unsigned			wedged:1;
	unsigned			already_seen:1;
	unsigned			setup_stage:1;
	unsigned			stream_en:1;
};

struct ds5bridge_request {
	struct list_head		queue;		/* ep's requests */
	struct usb_request		req;
};

static inline struct ds5bridge_ep *usb_ep_to_ds5bridge_ep(struct usb_ep *_ep)
{
	return container_of(_ep, struct ds5bridge_ep, ep);
}

static inline struct ds5bridge_request *usb_request_to_ds5bridge_request
		(struct usb_request *_req)
{
	return container_of(_req, struct ds5bridge_request, req);
}

/*-------------------------------------------------------------------------*/

/*
 * Every device has ep0 plus a fixed, unique address for each remaining
 * endpoint.  Dynamic endpoint names from upstream dummy_hcd can assign the
 * same address as a later fixed endpoint in a composite gadget.  Keeping the
 * number in every name makes autoconfiguration collision-free.
 */

static const char ep0name[] = "ep0";

static const struct {
	const char *name;
	const struct usb_ep_caps caps;
} ep_info[] = {
#define EP_INFO(_name, _caps) \
	{ \
		.name = _name, \
		.caps = _caps, \
	}

#define TYPE_BULK_OR_INT	(USB_EP_CAPS_TYPE_BULK | USB_EP_CAPS_TYPE_INT)
#define TYPE_BULK_INT_OR_ISO	(TYPE_BULK_OR_INT | USB_EP_CAPS_TYPE_ISO)

	/* everyone has ep0 */
	EP_INFO(ep0name,
		USB_EP_CAPS(USB_EP_CAPS_TYPE_CONTROL, USB_EP_CAPS_DIR_ALL)),
	/* Preserve the standalone HID fixture's historical 0x81/0x02 pair. */
	EP_INFO("ep1in",
		USB_EP_CAPS(TYPE_BULK_INT_OR_ISO, USB_EP_CAPS_DIR_IN)),
	EP_INFO("ep2out",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_OUT)),
	/* UAC uses 0x01 OUT; interrupt traffic deliberately skips this EP. */
	EP_INFO("ep1out",
		USB_EP_CAPS(USB_EP_CAPS_TYPE_ISO, USB_EP_CAPS_DIR_OUT)),
	EP_INFO("ep2in",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_IN)),
	EP_INFO("ep3out",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_OUT)),
	EP_INFO("ep3in",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_IN)),
	EP_INFO("ep4out",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_OUT)),
	EP_INFO("ep4in",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_IN)),
	EP_INFO("ep5out",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_OUT)),
	EP_INFO("ep5in",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_IN)),
	EP_INFO("ep6out",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_OUT)),
	EP_INFO("ep6in",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_IN)),
	EP_INFO("ep7out",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_OUT)),
	EP_INFO("ep7in",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_IN)),
	EP_INFO("ep8out",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_OUT)),
	EP_INFO("ep8in",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_IN)),
	EP_INFO("ep9out",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_OUT)),
	EP_INFO("ep9in",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_IN)),
	EP_INFO("ep10out",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_OUT)),
	EP_INFO("ep10in",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_IN)),
	EP_INFO("ep11out",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_OUT)),
	EP_INFO("ep11in",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_IN)),
	EP_INFO("ep12out",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_OUT)),
	EP_INFO("ep12in",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_IN)),
	EP_INFO("ep13out",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_OUT)),
	EP_INFO("ep13in",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_IN)),
	EP_INFO("ep14out",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_OUT)),
	EP_INFO("ep14in",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_IN)),
	EP_INFO("ep15out",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_OUT)),
	EP_INFO("ep15in",
		USB_EP_CAPS(TYPE_BULK_OR_INT, USB_EP_CAPS_DIR_IN)),

#undef EP_INFO
};

#define DS5BRIDGE_ENDPOINTS	ARRAY_SIZE(ep_info)

/*-------------------------------------------------------------------------*/

#define FIFO_SIZE		64

struct urbp {
	struct urb		*urb;
	struct list_head	urbp_list;
	struct sg_mapping_iter	miter;
	u64			next_uframe;
	u32			iso_packet;
	u32			miter_started;
};

struct ds5bridge_periodic_ep {
	u64			next_uframe;
	u32			interval_uframes;
};

struct ds5bridge_bandwidth_ep {
	u32			service_ns;
	u32			average_ns;
	u8			type;
};


enum ds5bridge_rh_state {
	DS5BRIDGE_RH_RESET,
	DS5BRIDGE_RH_SUSPENDED,
	DS5BRIDGE_RH_RUNNING
};

struct ds5bridge_hcd {
	struct ds5bridge			*dum;
	enum ds5bridge_rh_state		rh_state;
	struct hrtimer			timer;
	u32				port_status;
	u32				old_status;
	unsigned long			re_timeout;

	struct usb_device		*udev;
	struct list_head		urbp_list;
	struct urbp			*next_frame_urbp;
	struct ds5bridge_periodic_ep periodic_ep[DS5BRIDGE_PERIODIC_EP_COUNT];
	struct ds5bridge_bandwidth_ep bandwidth[DS5BRIDGE_PERIODIC_EP_COUNT];
	struct ds5bridge_bandwidth_ep new_bandwidth[DS5BRIDGE_PERIODIC_EP_COUNT];
	u64				bandwidth_rejections;
	u64				timer_deadline_ns;

	u32				stream_en_ep;
	u8				num_stream[30 / 2];

	unsigned			timer_pending:1;
	unsigned			active:1;
	unsigned			old_active:1;
	unsigned			resuming:1;
};

struct ds5bridge {
	spinlock_t			lock;

	/*
	 * DEVICE/GADGET side support
	 */
	struct ds5bridge_ep			ep[DS5BRIDGE_ENDPOINTS];
	int				address;
	int				callback_usage;
	struct usb_gadget		gadget;
	struct usb_gadget_driver	*driver;
	struct ds5bridge_request		fifo_req;
	u8				fifo_buf[FIFO_SIZE];
	u16				devstatus;
	unsigned			ints_enabled:1;
	unsigned			udc_suspended:1;
	unsigned			pullup_requested:1;
	unsigned			connect_ready:1;
	unsigned			pullup:1;

	/*
	 * HOST side support
	 */
	struct ds5bridge_hcd		*hs_hcd;
	struct ds5bridge_hcd		*ss_hcd;
};

static inline struct ds5bridge_hcd *hcd_to_ds5bridge_hcd(struct usb_hcd *hcd)
{
	return (struct ds5bridge_hcd *) (hcd->hcd_priv);
}

static inline struct usb_hcd *ds5bridge_hcd_to_hcd(struct ds5bridge_hcd *dum)
{
	return container_of((void *) dum, struct usb_hcd, hcd_priv);
}

static inline struct device *ds5bridge_dev(struct ds5bridge_hcd *dum)
{
	return ds5bridge_hcd_to_hcd(dum)->self.controller;
}

static inline struct device *udc_dev(struct ds5bridge *dum)
{
	return dum->gadget.dev.parent;
}

static u64 ds5bridge_now_uframe(void)
{
	return div_u64(ktime_get_ns(), DS5BRIDGE_UFRAME_NSECS);
}

static u64 ds5bridge_uframe_deadline_ns(u64 uframe)
{
	return uframe * DS5BRIDGE_UFRAME_NSECS;
}

static u64 ds5bridge_next_periodic_uframe(u64 next, u32 interval, u64 now)
{
	if (next > now)
		return next;

	return next + (div64_u64(now - next, interval) + 1) * interval;
}

/* Caller holds dum->lock. A newly earlier deadline may replace an active one. */
static void ds5bridge_schedule_timer(struct ds5bridge_hcd *dum_hcd,
		u64 deadline_ns)
{
	if (dum_hcd->timer_pending &&
	    dum_hcd->timer_deadline_ns <= deadline_ns)
		return;

	dum_hcd->timer_pending = 1;
	dum_hcd->timer_deadline_ns = deadline_ns;
	hrtimer_start(&dum_hcd->timer, ns_to_ktime(deadline_ns),
			HRTIMER_MODE_ABS_SOFT);
}

static inline struct ds5bridge *ep_to_ds5bridge(struct ds5bridge_ep *ep)
{
	return container_of(ep->gadget, struct ds5bridge, gadget);
}

static inline struct ds5bridge_hcd *gadget_to_ds5bridge_hcd(struct usb_gadget *gadget)
{
	struct ds5bridge *dum = container_of(gadget, struct ds5bridge, gadget);
	if (dum->gadget.speed == USB_SPEED_SUPER)
		return dum->ss_hcd;
	else
		return dum->hs_hcd;
}

static inline struct ds5bridge *gadget_dev_to_ds5bridge(struct device *dev)
{
	return container_of(dev, struct ds5bridge, gadget.dev);
}

/*-------------------------------------------------------------------------*/

/* DEVICE/GADGET SIDE UTILITY ROUTINES */

/* called with spinlock held */
static void nuke(struct ds5bridge *dum, struct ds5bridge_ep *ep)
{
	while (!list_empty(&ep->queue)) {
		struct ds5bridge_request	*req;

		req = list_entry(ep->queue.next, struct ds5bridge_request, queue);
		list_del_init(&req->queue);
		req->req.status = -ESHUTDOWN;

		spin_unlock(&dum->lock);
		usb_gadget_giveback_request(&ep->ep, &req->req);
		spin_lock(&dum->lock);
	}
}

/* caller must hold lock */
static void stop_activity(struct ds5bridge *dum)
{
	int i;

	/* prevent any more requests */
	dum->address = 0;

	/* The timer is left running so that outstanding URBs can fail */

	/* nuke any pending requests first, so driver i/o is quiesced */
	for (i = 0; i < DS5BRIDGE_ENDPOINTS; ++i)
		nuke(dum, &dum->ep[i]);

	/* driver now does any non-usb quiescing necessary */
}

/**
 * set_link_state_by_speed() - Sets the current state of the link according to
 *	the hcd speed
 * @dum_hcd: pointer to the ds5bridge_hcd structure to update the link state for
 *
 * This function updates the port_status according to the link state and the
 * speed of the hcd.
 */
static void set_link_state_by_speed(struct ds5bridge_hcd *dum_hcd)
{
	struct ds5bridge *dum = dum_hcd->dum;

	if (ds5bridge_hcd_to_hcd(dum_hcd)->speed == HCD_USB3) {
		if ((dum_hcd->port_status & USB_SS_PORT_STAT_POWER) == 0) {
			dum_hcd->port_status = 0;
		} else if (!dum->pullup || dum->udc_suspended) {
			/* UDC suspend must cause a disconnect */
			dum_hcd->port_status &= ~(USB_PORT_STAT_CONNECTION |
						USB_PORT_STAT_ENABLE);
			if ((dum_hcd->old_status &
			     USB_PORT_STAT_CONNECTION) != 0)
				dum_hcd->port_status |=
					(USB_PORT_STAT_C_CONNECTION << 16);
		} else {
			/* device is connected and not suspended */
			dum_hcd->port_status |= (USB_PORT_STAT_CONNECTION |
						 USB_PORT_STAT_SPEED_5GBPS) ;
			if ((dum_hcd->old_status &
			     USB_PORT_STAT_CONNECTION) == 0)
				dum_hcd->port_status |=
					(USB_PORT_STAT_C_CONNECTION << 16);
			if ((dum_hcd->port_status & USB_PORT_STAT_ENABLE) &&
			    (dum_hcd->port_status &
			     USB_PORT_STAT_LINK_STATE) == USB_SS_PORT_LS_U0 &&
			    dum_hcd->rh_state != DS5BRIDGE_RH_SUSPENDED)
				dum_hcd->active = 1;
		}
	} else {
		if ((dum_hcd->port_status & USB_PORT_STAT_POWER) == 0) {
			dum_hcd->port_status = 0;
		} else if (!dum->pullup || dum->udc_suspended) {
			/* UDC suspend must cause a disconnect */
			dum_hcd->port_status &= ~(USB_PORT_STAT_CONNECTION |
						USB_PORT_STAT_ENABLE |
						USB_PORT_STAT_LOW_SPEED |
						USB_PORT_STAT_HIGH_SPEED |
						USB_PORT_STAT_SUSPEND);
			if ((dum_hcd->old_status &
			     USB_PORT_STAT_CONNECTION) != 0)
				dum_hcd->port_status |=
					(USB_PORT_STAT_C_CONNECTION << 16);
		} else {
			dum_hcd->port_status |= USB_PORT_STAT_CONNECTION;
			if ((dum_hcd->old_status &
			     USB_PORT_STAT_CONNECTION) == 0)
				dum_hcd->port_status |=
					(USB_PORT_STAT_C_CONNECTION << 16);
			if ((dum_hcd->port_status & USB_PORT_STAT_ENABLE) == 0)
				dum_hcd->port_status &= ~USB_PORT_STAT_SUSPEND;
			else if ((dum_hcd->port_status &
				  USB_PORT_STAT_SUSPEND) == 0 &&
					dum_hcd->rh_state != DS5BRIDGE_RH_SUSPENDED)
				dum_hcd->active = 1;
		}
	}
}

/* caller must hold lock */
static void set_link_state(struct ds5bridge_hcd *dum_hcd)
	__must_hold(&dum->lock)
{
	struct ds5bridge *dum = dum_hcd->dum;
	unsigned int power_bit;

	dum_hcd->active = 0;
	if (dum->pullup)
		if ((ds5bridge_hcd_to_hcd(dum_hcd)->speed == HCD_USB3 &&
		     dum->gadget.speed != USB_SPEED_SUPER) ||
		    (ds5bridge_hcd_to_hcd(dum_hcd)->speed != HCD_USB3 &&
		     dum->gadget.speed == USB_SPEED_SUPER))
			return;

	set_link_state_by_speed(dum_hcd);
	power_bit = (ds5bridge_hcd_to_hcd(dum_hcd)->speed == HCD_USB3 ?
			USB_SS_PORT_STAT_POWER : USB_PORT_STAT_POWER);

	if ((dum_hcd->port_status & USB_PORT_STAT_ENABLE) == 0 ||
	     dum_hcd->active)
		dum_hcd->resuming = 0;

	/* Currently !connected or in reset */
	if ((dum_hcd->port_status & power_bit) == 0 ||
			(dum_hcd->port_status & USB_PORT_STAT_RESET) != 0) {
		unsigned int disconnect = power_bit &
				dum_hcd->old_status & (~dum_hcd->port_status);
		unsigned int reset = USB_PORT_STAT_RESET &
				(~dum_hcd->old_status) & dum_hcd->port_status;

		/* Report reset and disconnect events to the driver */
		if (dum->ints_enabled && (disconnect || reset)) {
			stop_activity(dum);
			++dum->callback_usage;
			spin_unlock(&dum->lock);
			if (reset)
				usb_gadget_udc_reset(&dum->gadget, dum->driver);
			else
				dum->driver->disconnect(&dum->gadget);
			spin_lock(&dum->lock);
			--dum->callback_usage;
		}
	} else if (dum_hcd->active != dum_hcd->old_active &&
			dum->ints_enabled) {
		++dum->callback_usage;
		spin_unlock(&dum->lock);
		if (dum_hcd->old_active && dum->driver->suspend)
			dum->driver->suspend(&dum->gadget);
		else if (!dum_hcd->old_active &&  dum->driver->resume)
			dum->driver->resume(&dum->gadget);
		spin_lock(&dum->lock);
		--dum->callback_usage;
	}

	dum_hcd->old_status = dum_hcd->port_status;
	dum_hcd->old_active = dum_hcd->active;
}

/*-------------------------------------------------------------------------*/

/* DEVICE/GADGET SIDE DRIVER
 *
 * This only tracks gadget state.  All the work is done when the host
 * side tries some (emulated) i/o operation.  Real device controller
 * drivers would do real i/o using dma, fifos, irqs, timers, etc.
 */

#define is_enabled(dum) \
	(dum->port_status & USB_PORT_STAT_ENABLE)

static int ds5bridge_enable(struct usb_ep *_ep,
		const struct usb_endpoint_descriptor *desc)
{
	struct ds5bridge		*dum;
	struct ds5bridge_hcd	*dum_hcd;
	struct ds5bridge_ep		*ep;
	unsigned		max;
	int			retval;

	ep = usb_ep_to_ds5bridge_ep(_ep);
	if (!_ep || !desc || ep->desc || _ep->name == ep0name
			|| desc->bDescriptorType != USB_DT_ENDPOINT)
		return -EINVAL;
	dum = ep_to_ds5bridge(ep);
	if (!dum->driver)
		return -ESHUTDOWN;

	dum_hcd = gadget_to_ds5bridge_hcd(&dum->gadget);
	if (!is_enabled(dum_hcd))
		return -ESHUTDOWN;

	/*
	 * For HS/FS devices only bits 0..10 of the wMaxPacketSize represent the
	 * maximum packet size.
	 * For SS devices the wMaxPacketSize is limited by 1024.
	 */
	max = usb_endpoint_maxp(desc);

	/* drivers must not request bad settings, since lower levels
	 * (hardware or its drivers) may not check.  some endpoints
	 * can't do iso, many have maxpacket limitations, etc.
	 *
	 * since this "hardware" driver is here to help debugging, we
	 * have some extra sanity checks.  (there could be more though,
	 * especially for "ep9out" style fixed function ones.)
	 */
	retval = -EINVAL;
	switch (usb_endpoint_type(desc)) {
	case USB_ENDPOINT_XFER_BULK:
		if (strstr(ep->ep.name, "-iso")
				|| strstr(ep->ep.name, "-int")) {
			goto done;
		}
		switch (dum->gadget.speed) {
		case USB_SPEED_SUPER:
			if (max == 1024)
				break;
			goto done;
		case USB_SPEED_HIGH:
			if (max == 512)
				break;
			goto done;
		case USB_SPEED_FULL:
			if (max == 8 || max == 16 || max == 32 || max == 64)
				/* we'll fake any legal size */
				break;
			/* save a return statement */
			fallthrough;
		default:
			goto done;
		}
		break;
	case USB_ENDPOINT_XFER_INT:
		if (strstr(ep->ep.name, "-iso")) /* bulk is ok */
			goto done;
		/* real hardware might not handle all packet sizes */
		switch (dum->gadget.speed) {
		case USB_SPEED_SUPER:
		case USB_SPEED_HIGH:
			if (max <= 1024)
				break;
			/* save a return statement */
			fallthrough;
		case USB_SPEED_FULL:
			if (max <= 64)
				break;
			/* save a return statement */
			fallthrough;
		default:
			if (max <= 8)
				break;
			goto done;
		}
		break;
	case USB_ENDPOINT_XFER_ISOC:
		if (strstr(ep->ep.name, "-bulk")
				|| strstr(ep->ep.name, "-int"))
			goto done;
		if (!desc->bInterval || desc->bInterval > 16)
			goto done;
		if (usb_endpoint_maxp_mult(desc) != 1)
			goto done;
		/* real hardware might not handle all packet sizes */
		switch (dum->gadget.speed) {
		case USB_SPEED_SUPER:
		case USB_SPEED_HIGH:
			if (max <= 1024)
				break;
			/* save a return statement */
			fallthrough;
		case USB_SPEED_FULL:
			if (max <= 1023)
				break;
			/* save a return statement */
			fallthrough;
		default:
			goto done;
		}
		break;
	default:
		/* few chips support control except on ep0 */
		goto done;
	}

	_ep->maxpacket = max;
	if (usb_ss_max_streams(_ep->comp_desc)) {
		if (!usb_endpoint_xfer_bulk(desc)) {
			dev_err(udc_dev(dum), "Can't enable stream support on "
					"non-bulk ep %s\n", _ep->name);
			return -EINVAL;
		}
		ep->stream_en = 1;
	}
	ep->desc = desc;

	dev_dbg(udc_dev(dum), "enabled %s (ep%d%s-%s) maxpacket %d stream %s\n",
		_ep->name,
		desc->bEndpointAddress & 0x0f,
		(desc->bEndpointAddress & USB_DIR_IN) ? "in" : "out",
		usb_ep_type_string(usb_endpoint_type(desc)),
		max, str_enabled_disabled(ep->stream_en));

	/* at this point real hardware should be NAKing transfers
	 * to that endpoint, until a buffer is queued to it.
	 */
	ep->halted = ep->wedged = 0;
	retval = 0;
done:
	return retval;
}

static int ds5bridge_disable(struct usb_ep *_ep)
{
	struct ds5bridge_ep		*ep;
	struct ds5bridge		*dum;
	unsigned long		flags;

	ep = usb_ep_to_ds5bridge_ep(_ep);
	if (!_ep || !ep->desc || _ep->name == ep0name)
		return -EINVAL;
	dum = ep_to_ds5bridge(ep);

	spin_lock_irqsave(&dum->lock, flags);
	ep->desc = NULL;
	ep->stream_en = 0;
	nuke(dum, ep);
	spin_unlock_irqrestore(&dum->lock, flags);

	dev_dbg(udc_dev(dum), "disabled %s\n", _ep->name);
	return 0;
}

static struct usb_request *ds5bridge_alloc_request(struct usb_ep *_ep,
		gfp_t mem_flags)
{
	struct ds5bridge_request	*req;

	if (!_ep)
		return NULL;

	req = kzalloc(sizeof(*req), mem_flags);
	if (!req)
		return NULL;
	INIT_LIST_HEAD(&req->queue);
	return &req->req;
}

static void ds5bridge_free_request(struct usb_ep *_ep, struct usb_request *_req)
{
	struct ds5bridge_request	*req;

	if (!_ep || !_req) {
		WARN_ON(1);
		return;
	}

	req = usb_request_to_ds5bridge_request(_req);
	WARN_ON(!list_empty(&req->queue));
	kfree(req);
}

static void fifo_complete(struct usb_ep *ep, struct usb_request *req)
{
}

static int ds5bridge_queue(struct usb_ep *_ep, struct usb_request *_req,
		gfp_t mem_flags)
{
	struct ds5bridge_ep		*ep;
	struct ds5bridge_request	*req;
	struct ds5bridge		*dum;
	struct ds5bridge_hcd	*dum_hcd;
	unsigned long		flags;

	req = usb_request_to_ds5bridge_request(_req);
	if (!_req || !list_empty(&req->queue) || !_req->complete)
		return -EINVAL;

	ep = usb_ep_to_ds5bridge_ep(_ep);
	if (!_ep || (!ep->desc && _ep->name != ep0name))
		return -EINVAL;

	dum = ep_to_ds5bridge(ep);
	dum_hcd = gadget_to_ds5bridge_hcd(&dum->gadget);
	if (!dum->driver || !is_enabled(dum_hcd))
		return -ESHUTDOWN;

#if 0
	dev_dbg(udc_dev(dum), "ep %p queue req %p to %s, len %d buf %p\n",
			ep, _req, _ep->name, _req->length, _req->buf);
#endif
	_req->status = -EINPROGRESS;
	_req->actual = 0;
	spin_lock_irqsave(&dum->lock, flags);

	/* implement an emulated single-request FIFO */
	if (ep->desc && (ep->desc->bEndpointAddress & USB_DIR_IN) &&
			list_empty(&dum->fifo_req.queue) &&
			list_empty(&ep->queue) &&
			_req->length <= FIFO_SIZE) {
		req = &dum->fifo_req;
		req->req = *_req;
		req->req.buf = dum->fifo_buf;
		memcpy(dum->fifo_buf, _req->buf, _req->length);
		req->req.context = dum;
		req->req.complete = fifo_complete;

		list_add_tail(&req->queue, &ep->queue);
		spin_unlock(&dum->lock);
		_req->actual = _req->length;
		_req->status = 0;
		usb_gadget_giveback_request(_ep, _req);
		spin_lock(&dum->lock);
	}  else
		list_add_tail(&req->queue, &ep->queue);
	spin_unlock_irqrestore(&dum->lock, flags);

	/* real hardware would likely enable transfers here, in case
	 * it'd been left NAKing.
	 */
	return 0;
}

static int ds5bridge_dequeue(struct usb_ep *_ep, struct usb_request *_req)
{
	struct ds5bridge_ep		*ep;
	struct ds5bridge		*dum;
	int			retval = -EINVAL;
	unsigned long		flags;
	struct ds5bridge_request	*req = NULL, *iter;

	if (!_ep || !_req)
		return retval;
	ep = usb_ep_to_ds5bridge_ep(_ep);
	dum = ep_to_ds5bridge(ep);

	if (!dum->driver)
		return -ESHUTDOWN;

	spin_lock_irqsave(&dum->lock, flags);
	list_for_each_entry(iter, &ep->queue, queue) {
		if (&iter->req != _req)
			continue;
		list_del_init(&iter->queue);
		_req->status = -ECONNRESET;
		req = iter;
		retval = 0;
		break;
	}

	if (retval == 0) {
		dev_dbg(udc_dev(dum),
				"dequeued req %p from %s, len %d buf %p\n",
				req, _ep->name, _req->length, _req->buf);
		spin_unlock(&dum->lock);
		usb_gadget_giveback_request(_ep, _req);
		spin_lock(&dum->lock);
	}
	spin_unlock_irqrestore(&dum->lock, flags);
	return retval;
}

static int
ds5bridge_set_halt_and_wedge(struct usb_ep *_ep, int value, int wedged)
{
	struct ds5bridge_ep		*ep;
	struct ds5bridge		*dum;

	if (!_ep)
		return -EINVAL;
	ep = usb_ep_to_ds5bridge_ep(_ep);
	dum = ep_to_ds5bridge(ep);
	if (!dum->driver)
		return -ESHUTDOWN;
	if (ep->desc && usb_endpoint_xfer_isoc(ep->desc))
		return -EOPNOTSUPP;
	if (!value)
		ep->halted = ep->wedged = 0;
	else if (ep->desc && (ep->desc->bEndpointAddress & USB_DIR_IN) &&
			!list_empty(&ep->queue))
		return -EAGAIN;
	else {
		ep->halted = 1;
		if (wedged)
			ep->wedged = 1;
	}
	/* FIXME clear emulated data toggle too */
	return 0;
}

static int
ds5bridge_set_halt(struct usb_ep *_ep, int value)
{
	return ds5bridge_set_halt_and_wedge(_ep, value, 0);
}

static int ds5bridge_set_wedge(struct usb_ep *_ep)
{
	if (!_ep || _ep->name == ep0name)
		return -EINVAL;
	return ds5bridge_set_halt_and_wedge(_ep, 1, 1);
}

static const struct usb_ep_ops ds5bridge_ep_ops = {
	.enable		= ds5bridge_enable,
	.disable	= ds5bridge_disable,

	.alloc_request	= ds5bridge_alloc_request,
	.free_request	= ds5bridge_free_request,

	.queue		= ds5bridge_queue,
	.dequeue	= ds5bridge_dequeue,

	.set_halt	= ds5bridge_set_halt,
	.set_wedge	= ds5bridge_set_wedge,
};

/*-------------------------------------------------------------------------*/

/* there are both host and device side versions of this call ... */
static int ds5bridge_g_get_frame(struct usb_gadget *_gadget)
{
	return div_u64(ktime_get_ns(), NSEC_PER_MSEC) & 0x7ff;
}

static int ds5bridge_wakeup(struct usb_gadget *_gadget)
{
	struct ds5bridge_hcd *dum_hcd;

	dum_hcd = gadget_to_ds5bridge_hcd(_gadget);
	if (!(dum_hcd->dum->devstatus & ((1 << USB_DEVICE_B_HNP_ENABLE)
				| (1 << USB_DEVICE_REMOTE_WAKEUP))))
		return -EINVAL;
	if ((dum_hcd->port_status & USB_PORT_STAT_CONNECTION) == 0)
		return -ENOLINK;
	if ((dum_hcd->port_status & USB_PORT_STAT_SUSPEND) == 0 &&
			 dum_hcd->rh_state != DS5BRIDGE_RH_SUSPENDED)
		return -EIO;

	/* FIXME: What if the root hub is suspended but the port isn't? */

	/* hub notices our request, issues downstream resume, etc */
	dum_hcd->resuming = 1;
	dum_hcd->re_timeout = jiffies + msecs_to_jiffies(20);
	mod_timer(&ds5bridge_hcd_to_hcd(dum_hcd)->rh_timer, dum_hcd->re_timeout);
	return 0;
}

static int ds5bridge_set_selfpowered(struct usb_gadget *_gadget, int value)
{
	struct ds5bridge	*dum;

	_gadget->is_selfpowered = (value != 0);
	dum = gadget_to_ds5bridge_hcd(_gadget)->dum;
	if (value)
		dum->devstatus |= (1 << USB_DEVICE_SELF_POWERED);
	else
		dum->devstatus &= ~(1 << USB_DEVICE_SELF_POWERED);
	return 0;
}

static void ds5bridge_udc_update_ep0(struct ds5bridge *dum)
{
	if (dum->gadget.speed == USB_SPEED_SUPER)
		dum->ep[0].ep.maxpacket = 9;
	else
		dum->ep[0].ep.maxpacket = 64;
}

static int ds5bridge_pullup(struct usb_gadget *_gadget, int value)
{
	struct ds5bridge_hcd *dum_hcd;
	struct ds5bridge	*dum;
	unsigned long	flags;
	bool disconnect;

	dum = gadget_dev_to_ds5bridge(&_gadget->dev);
	dum_hcd = gadget_to_ds5bridge_hcd(_gadget);

	spin_lock_irqsave(&dum->lock, flags);
	disconnect = !value && dum->pullup;
	dum->pullup_requested = (value != 0);
	if (!value)
		dum->connect_ready = 0;
	dum->pullup = dum->pullup_requested && dum->connect_ready;
	set_link_state(dum_hcd);
	if (disconnect)
		stop_activity(dum);
	if (value == 0) {
		/*
		 * Emulate synchronize_irq(): wait for callbacks to finish.
		 * This seems to be the best place to emulate the call to
		 * synchronize_irq() that's in usb_gadget_remove_driver().
		 * Doing it in ds5bridge_udc_stop() would be too late since it
		 * is called after the unbind callback and unbind shouldn't
		 * be invoked until all the other callbacks are finished.
		 */
		while (dum->callback_usage > 0) {
			spin_unlock_irqrestore(&dum->lock, flags);
			usleep_range(1000, 2000);
			spin_lock_irqsave(&dum->lock, flags);
		}
	}
	spin_unlock_irqrestore(&dum->lock, flags);

	if (!value)
		usb_gadget_set_state(_gadget, USB_STATE_NOTATTACHED);

	usb_hcd_poll_rh_status(ds5bridge_hcd_to_hcd(dum_hcd));
	return 0;
}

static void ds5bridge_udc_set_speed(struct usb_gadget *_gadget,
		enum usb_device_speed speed)
{
	struct ds5bridge	*dum;

	dum = gadget_dev_to_ds5bridge(&_gadget->dev);
	dum->gadget.speed = speed;
	ds5bridge_udc_update_ep0(dum);
}

static void ds5bridge_udc_async_callbacks(struct usb_gadget *_gadget, bool enable)
{
	struct ds5bridge	*dum = gadget_dev_to_ds5bridge(&_gadget->dev);

	spin_lock_irq(&dum->lock);
	dum->ints_enabled = enable;
	spin_unlock_irq(&dum->lock);
}

static int ds5bridge_udc_start(struct usb_gadget *g,
		struct usb_gadget_driver *driver);
static int ds5bridge_udc_stop(struct usb_gadget *g);

static const struct usb_gadget_ops ds5bridge_ops = {
	.get_frame	= ds5bridge_g_get_frame,
	.wakeup		= ds5bridge_wakeup,
	.set_selfpowered = ds5bridge_set_selfpowered,
	.pullup		= ds5bridge_pullup,
	.udc_start	= ds5bridge_udc_start,
	.udc_stop	= ds5bridge_udc_stop,
	.udc_set_speed	= ds5bridge_udc_set_speed,
	.udc_async_callbacks = ds5bridge_udc_async_callbacks,
};

/*-------------------------------------------------------------------------*/

/* "function" sysfs attribute */
static ssize_t function_show(struct device *dev, struct device_attribute *attr,
		char *buf)
{
	struct ds5bridge	*dum = gadget_dev_to_ds5bridge(dev);

	if (!dum->driver || !dum->driver->function)
		return 0;
	return scnprintf(buf, PAGE_SIZE, "%s\n", dum->driver->function);
}
static DEVICE_ATTR_RO(function);

/* Hold host enumeration until userspace has primed synchronous HID reports. */
static ssize_t connect_ready_show(struct device *dev,
		struct device_attribute *attr, char *buf)
{
	struct ds5bridge *dum = dev_get_drvdata(dev);
	unsigned long flags;
	bool ready;

	spin_lock_irqsave(&dum->lock, flags);
	ready = dum->connect_ready;
	spin_unlock_irqrestore(&dum->lock, flags);

	return sysfs_emit(buf, "%u\n", ready);
}

static ssize_t connect_ready_store(struct device *dev,
		struct device_attribute *attr, const char *buf, size_t count)
{
	struct ds5bridge *dum = dev_get_drvdata(dev);
	struct ds5bridge_hcd *dum_hcd;
	unsigned long flags;
	bool ready;
	bool disconnect;
	int rc;

	rc = kstrtobool(buf, &ready);
	if (rc)
		return rc;

	dum_hcd = gadget_to_ds5bridge_hcd(&dum->gadget);
	spin_lock_irqsave(&dum->lock, flags);
	if (ready && !dum->pullup_requested) {
		spin_unlock_irqrestore(&dum->lock, flags);
		return -ENODEV;
	}
	disconnect = !ready && dum->pullup;
	dum->connect_ready = ready;
	dum->pullup = dum->pullup_requested && dum->connect_ready;
	set_link_state(dum_hcd);
	if (disconnect)
		stop_activity(dum);
	spin_unlock_irqrestore(&dum->lock, flags);

	if (!ready)
		usb_gadget_set_state(&dum->gadget, USB_STATE_NOTATTACHED);
	usb_hcd_poll_rh_status(ds5bridge_hcd_to_hcd(dum_hcd));

	return count;
}
static DEVICE_ATTR_RW(connect_ready);

/*-------------------------------------------------------------------------*/

/*
 * Driver registration/unregistration.
 *
 * This is basically hardware-specific; there's usually only one real USB
 * device (not host) controller since that's how USB devices are intended
 * to work.  So most implementations of these api calls will rely on the
 * fact that only one driver will ever bind to the hardware.  But curious
 * hardware can be built with discrete components, so the gadget API doesn't
 * require that assumption.
 *
 * For this emulator, it might be convenient to create a usb device
 * for each driver that registers:  just add to a big root hub.
 */

static int ds5bridge_udc_start(struct usb_gadget *g,
		struct usb_gadget_driver *driver)
{
	struct ds5bridge_hcd	*dum_hcd = gadget_to_ds5bridge_hcd(g);
	struct ds5bridge		*dum = dum_hcd->dum;

	switch (g->speed) {
	/* All the speeds we support */
	case USB_SPEED_LOW:
	case USB_SPEED_FULL:
	case USB_SPEED_HIGH:
	case USB_SPEED_SUPER:
		break;
	default:
		dev_err(ds5bridge_dev(dum_hcd), "Unsupported driver max speed %d\n",
				driver->max_speed);
		return -EINVAL;
	}

	/*
	 * DEVICE side init ... the layer above hardware, which
	 * can't enumerate without help from the driver we're binding.
	 */

	spin_lock_irq(&dum->lock);
	dum->devstatus = 0;
	dum->driver = driver;
	spin_unlock_irq(&dum->lock);

	return 0;
}

static int ds5bridge_udc_stop(struct usb_gadget *g)
{
	struct ds5bridge_hcd	*dum_hcd = gadget_to_ds5bridge_hcd(g);
	struct ds5bridge		*dum = dum_hcd->dum;

	spin_lock_irq(&dum->lock);
	dum->ints_enabled = 0;
	stop_activity(dum);
	dum->driver = NULL;
	spin_unlock_irq(&dum->lock);

	return 0;
}

#undef is_enabled

/* The gadget structure is stored inside the hcd structure and will be
 * released along with it. */
static void init_ds5bridge_udc_hw(struct ds5bridge *dum)
{
	int i;

	INIT_LIST_HEAD(&dum->gadget.ep_list);
	for (i = 0; i < DS5BRIDGE_ENDPOINTS; i++) {
		struct ds5bridge_ep	*ep = &dum->ep[i];

		if (!ep_info[i].name)
			break;
		ep->ep.name = ep_info[i].name;
		ep->ep.caps = ep_info[i].caps;
		ep->ep.ops = &ds5bridge_ep_ops;
		list_add_tail(&ep->ep.ep_list, &dum->gadget.ep_list);
		ep->halted = ep->wedged = ep->already_seen =
				ep->setup_stage = 0;
		usb_ep_set_maxpacket_limit(&ep->ep, ~0);
		ep->ep.max_streams = 16;
		ep->last_io = jiffies;
		ep->gadget = &dum->gadget;
		ep->desc = NULL;
		INIT_LIST_HEAD(&ep->queue);
	}

	dum->gadget.ep0 = &dum->ep[0].ep;
	list_del_init(&dum->ep[0].ep.ep_list);
	INIT_LIST_HEAD(&dum->fifo_req.queue);

#ifdef CONFIG_USB_OTG
	dum->gadget.is_otg = 1;
#endif
}

static int ds5bridge_udc_probe(struct platform_device *pdev)
{
	struct ds5bridge	*dum;
	unsigned long	flags;
	int		rc;

	dum = *((void **)dev_get_platdata(&pdev->dev));
	/* Clear usb_gadget region for new registration to udc-core */
	memzero_explicit(&dum->gadget, sizeof(struct usb_gadget));
	dum->gadget.name = gadget_name;
	dum->gadget.ops = &ds5bridge_ops;
	if (mod_data.is_super_speed)
		dum->gadget.max_speed = USB_SPEED_SUPER;
	else if (mod_data.is_high_speed)
		dum->gadget.max_speed = USB_SPEED_HIGH;
	else
		dum->gadget.max_speed = USB_SPEED_FULL;

	dum->gadget.dev.parent = &pdev->dev;
	init_ds5bridge_udc_hw(dum);
	spin_lock_irqsave(&dum->lock, flags);
	dum->pullup_requested = 0;
	dum->connect_ready = 0;
	dum->pullup = 0;
	spin_unlock_irqrestore(&dum->lock, flags);

	if (ds5bridge_should_fail(DS5BRIDGE_FAIL_UDC_ADD))
		rc = -ENOMEM;
	else
		rc = usb_add_gadget_udc(&pdev->dev, &dum->gadget);
	if (rc < 0)
		goto err_udc;

	if (ds5bridge_should_fail(DS5BRIDGE_FAIL_UDC_SYSFS_ADD))
		rc = -ENOMEM;
	else
		rc = device_create_file(&dum->gadget.dev, &dev_attr_function);
	if (rc < 0)
		goto err_dev;
	platform_set_drvdata(pdev, dum);
	if (ds5bridge_should_fail(
			DS5BRIDGE_FAIL_UDC_CONNECT_READY_SYSFS_ADD))
		rc = -ENOMEM;
	else
		rc = device_create_file(&pdev->dev, &dev_attr_connect_ready);
	if (rc < 0)
		goto err_connect_ready;
	return 0;

err_connect_ready:
	platform_set_drvdata(pdev, NULL);
	device_remove_file(&dum->gadget.dev, &dev_attr_function);

err_dev:
	usb_del_gadget_udc(&dum->gadget);
err_udc:
	return rc;
}

static void ds5bridge_udc_remove(struct platform_device *pdev)
{
	struct ds5bridge	*dum = platform_get_drvdata(pdev);

	device_remove_file(&pdev->dev, &dev_attr_connect_ready);
	device_remove_file(&dum->gadget.dev, &dev_attr_function);
	usb_del_gadget_udc(&dum->gadget);
}

static void ds5bridge_udc_pm(struct ds5bridge *dum, struct ds5bridge_hcd *dum_hcd,
		int suspend)
{
	spin_lock_irq(&dum->lock);
	dum->udc_suspended = suspend;
	set_link_state(dum_hcd);
	spin_unlock_irq(&dum->lock);
}

static int ds5bridge_udc_suspend(struct platform_device *pdev, pm_message_t state)
{
	struct ds5bridge		*dum = platform_get_drvdata(pdev);
	struct ds5bridge_hcd	*dum_hcd = gadget_to_ds5bridge_hcd(&dum->gadget);

	dev_dbg(&pdev->dev, "%s\n", __func__);
	ds5bridge_udc_pm(dum, dum_hcd, 1);
	usb_hcd_poll_rh_status(ds5bridge_hcd_to_hcd(dum_hcd));
	return 0;
}

static int ds5bridge_udc_resume(struct platform_device *pdev)
{
	struct ds5bridge		*dum = platform_get_drvdata(pdev);
	struct ds5bridge_hcd	*dum_hcd = gadget_to_ds5bridge_hcd(&dum->gadget);

	dev_dbg(&pdev->dev, "%s\n", __func__);
	ds5bridge_udc_pm(dum, dum_hcd, 0);
	usb_hcd_poll_rh_status(ds5bridge_hcd_to_hcd(dum_hcd));
	return 0;
}

static struct platform_driver ds5bridge_udc_driver = {
	.probe		= ds5bridge_udc_probe,
	.remove		= ds5bridge_udc_remove,
	.suspend	= ds5bridge_udc_suspend,
	.resume		= ds5bridge_udc_resume,
	.driver		= {
		.name	= gadget_name,
	},
};

/*-------------------------------------------------------------------------*/

static unsigned int ds5bridge_get_ep_idx(const struct usb_endpoint_descriptor *desc)
{
	unsigned int index;

	index = usb_endpoint_num(desc) << 1;
	if (usb_endpoint_dir_in(desc))
		index |= 1;
	return index;
}

static int ds5bridge_periodic_bandwidth(struct usb_device *udev,
		struct usb_host_endpoint *ep,
		struct ds5bridge_bandwidth_ep *bandwidth)
{
	const struct usb_endpoint_descriptor *desc = &ep->desc;
	u32 interval, max_packet;
	long bus_time;

	memset(bandwidth, 0, sizeof(*bandwidth));
	if (!usb_endpoint_xfer_int(desc) && !usb_endpoint_xfer_isoc(desc))
		return 0;
	if (!desc->bInterval)
		return -EINVAL;

	switch (udev->speed) {
	case USB_SPEED_HIGH:
		if (desc->bInterval > 16)
			return -EINVAL;
		interval = 1U << (desc->bInterval - 1);
		break;
	case USB_SPEED_FULL:
		if (usb_endpoint_xfer_isoc(desc)) {
			if (desc->bInterval > 16)
				return -EINVAL;
			interval = 1U << (desc->bInterval - 1);
		} else {
			interval = desc->bInterval;
		}
		break;
	case USB_SPEED_LOW:
		if (!usb_endpoint_xfer_int(desc))
			return -EINVAL;
		interval = desc->bInterval;
		break;
	default:
		return -EOPNOTSUPP;
	}

	max_packet = usb_endpoint_maxp(desc);
	max_packet *= usb_endpoint_maxp_mult(desc);
	if (!max_packet)
		return -EINVAL;
	bus_time = usb_calc_bus_time(udev->speed,
			usb_endpoint_dir_in(desc), usb_endpoint_xfer_isoc(desc),
			max_packet);
	if (bus_time < 0)
		return -EINVAL;

	bandwidth->service_ns = bus_time;
	bandwidth->average_ns = DIV_ROUND_UP_ULL((u64)bus_time, interval);
	bandwidth->type = usb_endpoint_type(desc);
	return 0;
}

static u32 ds5bridge_periodic_budget_ns(enum usb_device_speed speed)
{
	if (speed == USB_SPEED_HIGH)
		return DS5BRIDGE_HS_PERIODIC_BUDGET_NS;
	if (speed == USB_SPEED_FULL || speed == USB_SPEED_LOW)
		return DS5BRIDGE_FS_PERIODIC_BUDGET_NS;
	return 0;
}

static int ds5bridge_add_endpoint(struct usb_hcd *hcd,
		struct usb_device *udev, struct usb_host_endpoint *ep)
{
	struct ds5bridge_hcd *dum_hcd = hcd_to_ds5bridge_hcd(hcd);
	struct ds5bridge_bandwidth_ep bandwidth;
	unsigned long flags;
	unsigned int index;
	int rc;

	index = ds5bridge_get_ep_idx(&ep->desc);
	if (index >= DS5BRIDGE_PERIODIC_EP_COUNT)
		return -EINVAL;
	rc = ds5bridge_periodic_bandwidth(udev, ep, &bandwidth);
	if (rc)
		return rc;

	spin_lock_irqsave(&dum_hcd->dum->lock, flags);
	dum_hcd->new_bandwidth[index] = bandwidth;
	spin_unlock_irqrestore(&dum_hcd->dum->lock, flags);
	return 0;
}

static int ds5bridge_drop_endpoint(struct usb_hcd *hcd,
		struct usb_device *udev, struct usb_host_endpoint *ep)
{
	struct ds5bridge_hcd *dum_hcd = hcd_to_ds5bridge_hcd(hcd);
	unsigned long flags;
	unsigned int index;

	index = ds5bridge_get_ep_idx(&ep->desc);
	if (index >= DS5BRIDGE_PERIODIC_EP_COUNT)
		return -EINVAL;

	spin_lock_irqsave(&dum_hcd->dum->lock, flags);
	memset(&dum_hcd->new_bandwidth[index], 0,
	       sizeof(dum_hcd->new_bandwidth[index]));
	spin_unlock_irqrestore(&dum_hcd->dum->lock, flags);
	return 0;
}

static int ds5bridge_check_bandwidth(struct usb_hcd *hcd,
		struct usb_device *udev)
{
	struct ds5bridge_hcd *dum_hcd = hcd_to_ds5bridge_hcd(hcd);
	unsigned int interrupt_count = 0;
	unsigned int isoc_count = 0;
	unsigned long flags;
	u64 average_ns = 0;
	u64 peak_ns = 0;
	u32 budget_ns;
	int i;

	budget_ns = ds5bridge_periodic_budget_ns(udev->speed);
	if (!budget_ns)
		return -EOPNOTSUPP;

	spin_lock_irqsave(&dum_hcd->dum->lock, flags);
	for (i = 0; i < DS5BRIDGE_PERIODIC_EP_COUNT; i++) {
		average_ns += dum_hcd->new_bandwidth[i].average_ns;
		peak_ns += dum_hcd->new_bandwidth[i].service_ns;
		if (dum_hcd->new_bandwidth[i].type == USB_ENDPOINT_XFER_INT)
			interrupt_count++;
		else if (dum_hcd->new_bandwidth[i].type == USB_ENDPOINT_XFER_ISOC)
			isoc_count++;
	}
	/* No phase allocator exists yet, so every endpoint may be aligned. */
	if (peak_ns > budget_ns) {
		dum_hcd->bandwidth_rejections++;
		spin_unlock_irqrestore(&dum_hcd->dum->lock, flags);
		dev_info(ds5bridge_dev(dum_hcd),
			 "periodic schedule peak is %llu ns, budget is %u ns\n",
			 peak_ns, budget_ns);
		return -ENOSPC;
	}

	memcpy(dum_hcd->bandwidth, dum_hcd->new_bandwidth,
	       sizeof(dum_hcd->bandwidth));
	if (udev->speed == USB_SPEED_HIGH)
		hcd->self.bandwidth_allocated =
			DIV_ROUND_UP_ULL(average_ns * 8, NSEC_PER_USEC);
	else
		hcd->self.bandwidth_allocated =
			DIV_ROUND_UP_ULL(average_ns, NSEC_PER_USEC);
	hcd->self.bandwidth_int_reqs = interrupt_count;
	hcd->self.bandwidth_isoc_reqs = isoc_count;
	spin_unlock_irqrestore(&dum_hcd->dum->lock, flags);
	return 0;
}

static void ds5bridge_reset_bandwidth(struct usb_hcd *hcd,
		struct usb_device *udev)
{
	struct ds5bridge_hcd *dum_hcd = hcd_to_ds5bridge_hcd(hcd);
	unsigned long flags;

	spin_lock_irqsave(&dum_hcd->dum->lock, flags);
	memcpy(dum_hcd->new_bandwidth, dum_hcd->bandwidth,
	       sizeof(dum_hcd->new_bandwidth));
	spin_unlock_irqrestore(&dum_hcd->dum->lock, flags);
}

/* HOST SIDE DRIVER
 *
 * this uses the hcd framework to hook up to host side drivers.
 * its root hub will only have one device, otherwise it acts like
 * a normal host controller.
 *
 * when urbs are queued, they're just stuck on a list that we
 * scan in a timer callback.  that callback connects writes from
 * the host with reads from the device, and so on, based on the
 * usb 2.0 rules.
 */

static int ds5bridge_ep_stream_en(struct ds5bridge_hcd *dum_hcd, struct urb *urb)
{
	const struct usb_endpoint_descriptor *desc = &urb->ep->desc;
	u32 index;

	if (!usb_endpoint_xfer_bulk(desc))
		return 0;

	index = ds5bridge_get_ep_idx(desc);
	return (1 << index) & dum_hcd->stream_en_ep;
}

/*
 * The max stream number is saved as a nibble so for the 30 possible endpoints
 * we only 15 bytes of memory. Therefore we are limited to max 16 streams (0
 * means we use only 1 stream). The maximum according to the spec is 16bit so
 * if the 16 stream limit is about to go, the array size should be incremented
 * to 30 elements of type u16.
 */
static int get_max_streams_for_pipe(struct ds5bridge_hcd *dum_hcd,
		unsigned int pipe)
{
	int max_streams;

	max_streams = dum_hcd->num_stream[usb_pipeendpoint(pipe)];
	if (usb_pipeout(pipe))
		max_streams >>= 4;
	else
		max_streams &= 0xf;
	max_streams++;
	return max_streams;
}

static void set_max_streams_for_pipe(struct ds5bridge_hcd *dum_hcd,
		unsigned int pipe, unsigned int streams)
{
	int max_streams;

	streams--;
	max_streams = dum_hcd->num_stream[usb_pipeendpoint(pipe)];
	if (usb_pipeout(pipe)) {
		streams <<= 4;
		max_streams &= 0xf;
	} else {
		max_streams &= 0xf0;
	}
	max_streams |= streams;
	dum_hcd->num_stream[usb_pipeendpoint(pipe)] = max_streams;
}

static int ds5bridge_validate_stream(struct ds5bridge_hcd *dum_hcd, struct urb *urb)
{
	unsigned int max_streams;
	int enabled;

	enabled = ds5bridge_ep_stream_en(dum_hcd, urb);
	if (!urb->stream_id) {
		if (enabled)
			return -EINVAL;
		return 0;
	}
	if (!enabled)
		return -EINVAL;

	max_streams = get_max_streams_for_pipe(dum_hcd,
			usb_pipeendpoint(urb->pipe));
	if (urb->stream_id > max_streams) {
		dev_err(ds5bridge_dev(dum_hcd), "Stream id %d is out of range.\n",
				urb->stream_id);
		BUG();
		return -EINVAL;
	}
	return 0;
}

static u32 ds5bridge_urb_ep_index(struct urb *urb)
{
	u32 index = usb_pipeendpoint(urb->pipe) << 1;

	if (usb_urb_dir_in(urb))
		index |= 1;
	return index;
}

static bool ds5bridge_is_periodic_urb(const struct urb *urb)
{
	return usb_pipetype(urb->pipe) == PIPE_INTERRUPT ||
	       usb_pipetype(urb->pipe) == PIPE_ISOCHRONOUS;
}

static u32 ds5bridge_periodic_interval_uframes(const struct urb *urb)
{
	switch (urb->dev->speed) {
	case USB_SPEED_SUPER_PLUS:
	case USB_SPEED_SUPER:
	case USB_SPEED_HIGH:
		return urb->interval;
	case USB_SPEED_FULL:
		return urb->interval * 8;
	case USB_SPEED_LOW:
		if (usb_pipetype(urb->pipe) == PIPE_INTERRUPT)
			return urb->interval * 8;
		return 0;
	default:
		return 0;
	}
}

static void ds5bridge_set_iso_start_frame(struct urb *urb, u64 uframe)
{
	if (urb->dev->speed == USB_SPEED_FULL)
		urb->start_frame = (uframe >> 3) & 0x7ff;
	else
		urb->start_frame = uframe & 0x3fff;
}

/* Caller holds dum->lock. */
static bool ds5bridge_periodic_ep_active(struct ds5bridge_hcd *dum_hcd,
		u32 index)
{
	struct urbp *iter;

	list_for_each_entry(iter, &dum_hcd->urbp_list, urbp_list) {
		if (ds5bridge_is_periodic_urb(iter->urb) &&
		    ds5bridge_urb_ep_index(iter->urb) == index)
			return true;
	}
	return false;
}

static int ds5bridge_validate_iso_urb(struct urb *urb)
{
	u32 max_packet;
	int i;

	if (urb->number_of_packets <= 0 || urb->num_sgs)
		return -EINVAL;

	max_packet = usb_endpoint_maxp(&urb->ep->desc);
	max_packet *= usb_endpoint_maxp_mult(&urb->ep->desc);
	if (!max_packet)
		return -EINVAL;

	urb->actual_length = 0;
	urb->error_count = 0;
	for (i = 0; i < urb->number_of_packets; i++) {
		struct usb_iso_packet_descriptor *packet;

		packet = &urb->iso_frame_desc[i];
		if (packet->length > max_packet ||
		    packet->offset > urb->transfer_buffer_length ||
		    packet->length > urb->transfer_buffer_length - packet->offset)
			return -EINVAL;
		packet->actual_length = 0;
		packet->status = -EXDEV;
	}

	return 0;
}

/* Caller holds dum->lock. */
static int ds5bridge_prepare_periodic_urb(struct ds5bridge_hcd *dum_hcd,
		struct urbp *urbp)
{
	struct urb *urb = urbp->urb;
	struct ds5bridge_periodic_ep *periodic_ep;
	bool active;
	u32 index, interval;
	u64 now;
	int rc;

	if (!ds5bridge_is_periodic_urb(urb))
		return 0;

	interval = ds5bridge_periodic_interval_uframes(urb);
	if (!interval || !is_power_of_2(interval))
		return -EINVAL;

	if (usb_pipetype(urb->pipe) == PIPE_ISOCHRONOUS) {
		rc = ds5bridge_validate_iso_urb(urb);
		if (rc)
			return rc;
	}

	index = ds5bridge_urb_ep_index(urb);
	if (WARN_ON_ONCE(index >= DS5BRIDGE_PERIODIC_EP_COUNT))
		return -EINVAL;

	now = ds5bridge_now_uframe();
	periodic_ep = &dum_hcd->periodic_ep[index];
	active = ds5bridge_periodic_ep_active(dum_hcd, index);
	if (periodic_ep->interval_uframes != interval) {
		if (active)
			return -EINVAL;
		periodic_ep->interval_uframes = interval;
		periodic_ep->next_uframe = now + interval;
	} else if (!active) {
		periodic_ep->next_uframe = ds5bridge_next_periodic_uframe(
				periodic_ep->next_uframe, interval, now);
	}

	urbp->next_uframe = periodic_ep->next_uframe;
	if (usb_pipetype(urb->pipe) == PIPE_ISOCHRONOUS)
		ds5bridge_set_iso_start_frame(urb, urbp->next_uframe);
	return 0;
}

/* Caller holds dum->lock. */
static u64 ds5bridge_periodic_deadline(struct ds5bridge_hcd *dum_hcd,
		struct urbp *urbp)
{
	struct urb *urb = urbp->urb;
	struct ds5bridge_periodic_ep *periodic_ep;
	u32 index = ds5bridge_urb_ep_index(urb);

	periodic_ep = &dum_hcd->periodic_ep[index];
	urbp->next_uframe = max(urbp->next_uframe,
				  periodic_ep->next_uframe);
	if (usb_pipetype(urb->pipe) == PIPE_ISOCHRONOUS && !urbp->iso_packet)
		ds5bridge_set_iso_start_frame(urb, urbp->next_uframe);
	return urbp->next_uframe;
}

/* Caller holds dum->lock. One poll opportunity was consumed, even on NAK. */
static void ds5bridge_advance_interrupt(struct ds5bridge_hcd *dum_hcd,
		struct urbp *urbp, u64 now_uframe)
{
	struct urb *urb = urbp->urb;
	struct ds5bridge_periodic_ep *periodic_ep;
	u32 index = ds5bridge_urb_ep_index(urb);
	u32 interval;
	u64 next;

	periodic_ep = &dum_hcd->periodic_ep[index];
	interval = periodic_ep->interval_uframes;
	next = max(urbp->next_uframe, periodic_ep->next_uframe) + interval;
	next = ds5bridge_next_periodic_uframe(next, interval, now_uframe);
	periodic_ep->next_uframe = next;
	urbp->next_uframe = next;
}

static int ds5bridge_urb_enqueue(
	struct usb_hcd			*hcd,
	struct urb			*urb,
	gfp_t				mem_flags
) {
	struct ds5bridge_hcd *dum_hcd;
	struct urbp	*urbp;
	unsigned long	flags;
	int		rc;

	urbp = kmalloc(sizeof *urbp, mem_flags);
	if (!urbp)
		return -ENOMEM;
	urbp->urb = urb;
	urbp->miter_started = 0;
	urbp->next_uframe = 0;
	urbp->iso_packet = 0;

	dum_hcd = hcd_to_ds5bridge_hcd(hcd);
	spin_lock_irqsave(&dum_hcd->dum->lock, flags);

	rc = ds5bridge_validate_stream(dum_hcd, urb);
	if (rc) {
		kfree(urbp);
		goto done;
	}
	rc = ds5bridge_prepare_periodic_urb(dum_hcd, urbp);
	if (rc) {
		kfree(urbp);
		goto done;
	}

	rc = usb_hcd_link_urb_to_ep(hcd, urb);
	if (rc) {
		kfree(urbp);
		goto done;
	}

	if (!dum_hcd->udev) {
		dum_hcd->udev = urb->dev;
		usb_get_dev(dum_hcd->udev);
	} else if (unlikely(dum_hcd->udev != urb->dev))
		dev_err(ds5bridge_dev(dum_hcd), "usb_device address has changed!\n");

	list_add_tail(&urbp->urbp_list, &dum_hcd->urbp_list);
	urb->hcpriv = urbp;
	if (!dum_hcd->next_frame_urbp)
		dum_hcd->next_frame_urbp = urbp;
	if (usb_pipetype(urb->pipe) == PIPE_CONTROL)
		urb->error_count = 1;		/* mark as a new urb */

	/* Periodic URBs wait for their reserved service slot. */
	if (ds5bridge_is_periodic_urb(urb))
		ds5bridge_schedule_timer(dum_hcd,
			ds5bridge_uframe_deadline_ns(urbp->next_uframe));
	else
		ds5bridge_schedule_timer(dum_hcd,
			ktime_get_ns() + DS5BRIDGE_UFRAME_NSECS);

 done:
	spin_unlock_irqrestore(&dum_hcd->dum->lock, flags);
	return rc;
}

static int ds5bridge_urb_dequeue(struct usb_hcd *hcd, struct urb *urb, int status)
{
	struct ds5bridge_hcd *dum_hcd;
	unsigned long	flags;
	int		rc;

	/* giveback happens automatically in timer callback,
	 * so make sure the callback happens */
	dum_hcd = hcd_to_ds5bridge_hcd(hcd);
	spin_lock_irqsave(&dum_hcd->dum->lock, flags);

	rc = usb_hcd_check_unlink_urb(hcd, urb, status);
	if (rc == 0)
		ds5bridge_schedule_timer(dum_hcd, ktime_get_ns());

	spin_unlock_irqrestore(&dum_hcd->dum->lock, flags);
	return rc;
}

static int ds5bridge_perform_transfer(struct urb *urb, struct ds5bridge_request *req,
		u32 len)
{
	void *ubuf, *rbuf;
	struct urbp *urbp = urb->hcpriv;
	int to_host;
	struct sg_mapping_iter *miter = &urbp->miter;
	u32 trans = 0;
	u32 this_sg;
	bool next_sg;

	to_host = usb_urb_dir_in(urb);
	rbuf = req->req.buf + req->req.actual;

	if (!urb->num_sgs) {
		ubuf = urb->transfer_buffer + urb->actual_length;
		if (to_host)
			memcpy(ubuf, rbuf, len);
		else
			memcpy(rbuf, ubuf, len);
		return len;
	}

	if (!urbp->miter_started) {
		u32 flags = SG_MITER_ATOMIC;

		if (to_host)
			flags |= SG_MITER_TO_SG;
		else
			flags |= SG_MITER_FROM_SG;

		sg_miter_start(miter, urb->sg, urb->num_sgs, flags);
		urbp->miter_started = 1;
	}
	next_sg = sg_miter_next(miter);
	if (next_sg == false) {
		WARN_ON_ONCE(1);
		return -EINVAL;
	}
	do {
		ubuf = miter->addr;
		this_sg = min_t(u32, len, miter->length);
		miter->consumed = this_sg;
		trans += this_sg;

		if (to_host)
			memcpy(ubuf, rbuf, this_sg);
		else
			memcpy(rbuf, ubuf, this_sg);
		len -= this_sg;

		if (!len)
			break;
		next_sg = sg_miter_next(miter);
		if (next_sg == false) {
			WARN_ON_ONCE(1);
			return -EINVAL;
		}

		rbuf += this_sg;
	} while (1);

	sg_miter_stop(miter);
	return trans;
}

/* transfer up to a frame's worth; caller must own lock */
static int transfer(struct ds5bridge_hcd *dum_hcd, struct urb *urb,
		struct ds5bridge_ep *ep, int limit, int *status)
{
	struct ds5bridge		*dum = dum_hcd->dum;
	struct ds5bridge_request	*req;
	int			sent = 0;

top:
	/* if there's no request queued, the device is NAKing; return */
	list_for_each_entry(req, &ep->queue, queue) {
		unsigned	host_len, dev_len, len;
		int		is_short, to_host;
		int		rescan = 0;

		if (ds5bridge_ep_stream_en(dum_hcd, urb)) {
			if ((urb->stream_id != req->req.stream_id))
				continue;
		}

		/* 1..N packets of ep->ep.maxpacket each ... the last one
		 * may be short (including zero length).
		 *
		 * writer can send a zlp explicitly (length 0) or implicitly
		 * (length mod maxpacket zero, and 'zero' flag); they always
		 * terminate reads.
		 */
		host_len = urb->transfer_buffer_length - urb->actual_length;
		dev_len = req->req.length - req->req.actual;
		len = min(host_len, dev_len);

		/* FIXME update emulated data toggle too */

		to_host = usb_urb_dir_in(urb);
		if (unlikely(len == 0))
			is_short = 1;
		else {
			/* not enough bandwidth left? */
			if (limit < ep->ep.maxpacket && limit < len)
				break;
			len = min_t(unsigned, len, limit);
			if (len == 0)
				break;

			/* send multiple of maxpacket first, then remainder */
			if (len >= ep->ep.maxpacket) {
				is_short = 0;
				if (len % ep->ep.maxpacket)
					rescan = 1;
				len -= len % ep->ep.maxpacket;
			} else {
				is_short = 1;
			}

			len = ds5bridge_perform_transfer(urb, req, len);

			ep->last_io = jiffies;
			if ((int)len < 0) {
				req->req.status = len;
			} else {
				limit -= len;
				sent += len;
				urb->actual_length += len;
				req->req.actual += len;
			}
		}

		/* short packets terminate, maybe with overflow/underflow.
		 * it's only really an error to write too much.
		 *
		 * partially filling a buffer optionally blocks queue advances
		 * (so completion handlers can clean up the queue) but we don't
		 * need to emulate such data-in-flight.
		 */
		if (is_short) {
			if (host_len == dev_len) {
				req->req.status = 0;
				*status = 0;
			} else if (to_host) {
				req->req.status = 0;
				if (dev_len > host_len)
					*status = -EOVERFLOW;
				else
					*status = 0;
			} else {
				*status = 0;
				if (host_len > dev_len)
					req->req.status = -EOVERFLOW;
				else
					req->req.status = 0;
			}

		/*
		 * many requests terminate without a short packet.
		 * send a zlp if demanded by flags.
		 */
		} else {
			if (req->req.length == req->req.actual) {
				if (req->req.zero && to_host)
					rescan = 1;
				else
					req->req.status = 0;
			}
			if (urb->transfer_buffer_length == urb->actual_length) {
				if (urb->transfer_flags & URB_ZERO_PACKET &&
				    !to_host)
					rescan = 1;
				else
					*status = 0;
			}
		}

		/* device side completion --> continuable */
		if (req->req.status != -EINPROGRESS) {
			list_del_init(&req->queue);

			spin_unlock(&dum->lock);
			usb_gadget_giveback_request(&ep->ep, &req->req);
			spin_lock(&dum->lock);

			/* requests might have been unlinked... */
			rescan = 1;
		}

		/* host side completion --> terminate */
		if (*status != -EINPROGRESS)
			break;

		/* rescan to continue with any other queued i/o */
		if (rescan)
			goto top;
	}
	return sent;
}

/* Caller holds dum->lock. */
static void ds5bridge_advance_iso(struct ds5bridge_hcd *dum_hcd,
		struct urbp *urbp, u32 packets)
{
	struct ds5bridge_periodic_ep *periodic_ep;
	u32 index = ds5bridge_urb_ep_index(urbp->urb);
	u32 interval;
	u64 next;

	periodic_ep = &dum_hcd->periodic_ep[index];
	interval = periodic_ep->interval_uframes;
	next = max(urbp->next_uframe, periodic_ep->next_uframe);
	next += (u64)packets * interval;
	periodic_ep->next_uframe = next;
	urbp->next_uframe = next;
}

/*
 * Consume expired descriptors without replaying old audio in a burst, then
 * transfer at most the newest due packet.  Caller holds dum->lock.
 */
static int ds5bridge_transfer_iso_out(struct ds5bridge_hcd *dum_hcd,
		struct urbp *urbp, struct ds5bridge_ep *ep, u64 now_uframe,
		int *status)
{
	struct ds5bridge *dum = dum_hcd->dum;
	struct ds5bridge_periodic_ep *periodic_ep;
	struct ds5bridge_request *req = NULL;
	struct usb_iso_packet_descriptor *packet;
	struct urb *urb = urbp->urb;
	u32 index = ds5bridge_urb_ep_index(urb);
	u32 copied = 0;
	u32 missed;
	u32 remaining;
	u64 late_slots;

	periodic_ep = &dum_hcd->periodic_ep[index];
	late_slots = div64_u64(now_uframe - urbp->next_uframe,
				 periodic_ep->interval_uframes);
	remaining = urb->number_of_packets - urbp->iso_packet;
	missed = min_t(u64, late_slots, remaining);
	while (missed--) {
		packet = &urb->iso_frame_desc[urbp->iso_packet++];
		packet->actual_length = 0;
		packet->status = -EXDEV;
		urb->error_count++;
		ds5bridge_advance_iso(dum_hcd, urbp, 1);
	}

	if (urbp->iso_packet == urb->number_of_packets) {
		*status = 0;
		return 0;
	}

	packet = &urb->iso_frame_desc[urbp->iso_packet++];
	packet->actual_length = 0;
	if (!packet->length) {
		packet->status = 0;
	} else if (list_empty(&ep->queue)) {
		packet->status = -EXDEV;
		urb->error_count++;
	} else {
		u32 request_remaining;

		req = list_first_entry(&ep->queue, struct ds5bridge_request,
				       queue);
		if (WARN_ON_ONCE(req->req.actual > req->req.length))
			request_remaining = 0;
		else
			request_remaining = req->req.length - req->req.actual;
		copied = min(packet->length, request_remaining);
		if (copied)
			memcpy(req->req.buf + req->req.actual,
			       urb->transfer_buffer + packet->offset, copied);

		req->req.actual += copied;
		packet->actual_length = copied;
		urb->actual_length += copied;
		if (copied == packet->length) {
			packet->status = 0;
			req->req.status = 0;
		} else {
			packet->status = -EOVERFLOW;
			req->req.status = -EOVERFLOW;
			urb->error_count++;
		}
		list_del_init(&req->queue);
		ep->last_io = jiffies;
	}

	ds5bridge_advance_iso(dum_hcd, urbp, 1);
	if (urbp->iso_packet == urb->number_of_packets)
		*status = 0;

	if (req) {
		spin_unlock(&dum->lock);
		usb_gadget_giveback_request(&ep->ep, &req->req);
		spin_lock(&dum->lock);
	}

	return copied;
}

/*
 * Consume expired descriptors without replaying old audio in a burst, then
 * transfer at most the newest due packet.  A short IN packet is successful;
 * a gadget request larger than the host packet is an overflow.  Caller holds
 * dum->lock.
 */
static int ds5bridge_transfer_iso_in(struct ds5bridge_hcd *dum_hcd,
		struct urbp *urbp, struct ds5bridge_ep *ep, u64 now_uframe,
		int *status)
{
	struct ds5bridge *dum = dum_hcd->dum;
	struct ds5bridge_periodic_ep *periodic_ep;
	struct ds5bridge_request *req = NULL;
	struct usb_iso_packet_descriptor *packet;
	struct urb *urb = urbp->urb;
	u32 index = ds5bridge_urb_ep_index(urb);
	u32 copied = 0;
	u32 missed;
	u32 remaining;
	u64 late_slots;

	periodic_ep = &dum_hcd->periodic_ep[index];
	late_slots = div64_u64(now_uframe - urbp->next_uframe,
				 periodic_ep->interval_uframes);
	remaining = urb->number_of_packets - urbp->iso_packet;
	missed = min_t(u64, late_slots, remaining);
	while (missed--) {
		packet = &urb->iso_frame_desc[urbp->iso_packet++];
		packet->actual_length = 0;
		packet->status = -EXDEV;
		urb->error_count++;
		ds5bridge_advance_iso(dum_hcd, urbp, 1);
	}

	if (urbp->iso_packet == urb->number_of_packets) {
		*status = 0;
		return 0;
	}

	packet = &urb->iso_frame_desc[urbp->iso_packet++];
	packet->actual_length = 0;
	if (list_empty(&ep->queue)) {
		packet->status = -EXDEV;
		urb->error_count++;
	} else {
		u32 request_remaining;

		req = list_first_entry(&ep->queue, struct ds5bridge_request,
				       queue);
		if (WARN_ON_ONCE(req->req.actual > req->req.length))
			request_remaining = 0;
		else
			request_remaining = req->req.length - req->req.actual;
		copied = min(packet->length, request_remaining);
		if (copied)
			memcpy(urb->transfer_buffer + packet->offset,
			       req->req.buf + req->req.actual, copied);

		req->req.actual += copied;
		packet->actual_length = copied;
		urb->actual_length += copied;
		if (request_remaining <= packet->length) {
			packet->status = 0;
			req->req.status = 0;
		} else {
			packet->status = -EOVERFLOW;
			req->req.status = -EOVERFLOW;
			urb->error_count++;
		}
		list_del_init(&req->queue);
		ep->last_io = jiffies;
	}

	ds5bridge_advance_iso(dum_hcd, urbp, 1);
	if (urbp->iso_packet == urb->number_of_packets)
		*status = 0;

	if (req) {
		spin_unlock(&dum->lock);
		usb_gadget_giveback_request(&ep->ep, &req->req);
		spin_lock(&dum->lock);
	}

	return copied;
}

static int periodic_bytes(struct ds5bridge *dum, struct ds5bridge_ep *ep)
{
	int	limit;

	limit = ep->ep.maxpacket * usb_endpoint_maxp_mult(ep->desc);
	if (dum->gadget.speed == USB_SPEED_SUPER) {
		switch (usb_endpoint_type(ep->desc)) {
		case USB_ENDPOINT_XFER_ISOC:
			/* Sec. 4.4.8.2 USB3.0 Spec */
			limit = 3 * 16 * 1024 * 8;
			break;
		case USB_ENDPOINT_XFER_INT:
			/* Sec. 4.4.7.2 USB3.0 Spec */
			limit = 3 * 1024 * 8;
			break;
		case USB_ENDPOINT_XFER_BULK:
		default:
			break;
		}
	}
	return limit;
}

#define is_active(dum_hcd)	((dum_hcd->port_status & \
		(USB_PORT_STAT_CONNECTION | USB_PORT_STAT_ENABLE | \
			USB_PORT_STAT_SUSPEND)) \
		== (USB_PORT_STAT_CONNECTION | USB_PORT_STAT_ENABLE))

static struct ds5bridge_ep *find_endpoint(struct ds5bridge *dum, u8 address)
{
	int		i;

	if (!is_active((dum->gadget.speed == USB_SPEED_SUPER ?
			dum->ss_hcd : dum->hs_hcd)))
		return NULL;
	if (!dum->ints_enabled)
		return NULL;
	if ((address & ~USB_DIR_IN) == 0)
		return &dum->ep[0];
	for (i = 1; i < DS5BRIDGE_ENDPOINTS; i++) {
		struct ds5bridge_ep	*ep = &dum->ep[i];

		if (!ep->desc)
			continue;
		if (ep->desc->bEndpointAddress == address)
			return ep;
	}
	return NULL;
}

#undef is_active

#define Dev_Request	(USB_TYPE_STANDARD | USB_RECIP_DEVICE)
#define Dev_InRequest	(Dev_Request | USB_DIR_IN)
#define Intf_Request	(USB_TYPE_STANDARD | USB_RECIP_INTERFACE)
#define Intf_InRequest	(Intf_Request | USB_DIR_IN)
#define Ep_Request	(USB_TYPE_STANDARD | USB_RECIP_ENDPOINT)
#define Ep_InRequest	(Ep_Request | USB_DIR_IN)


/**
 * handle_control_request() - handles all control transfers
 * @dum_hcd: pointer to ds5bridge (the_controller)
 * @urb: the urb request to handle
 * @setup: pointer to the setup data for a USB device control
 *	 request
 * @status: pointer to request handling status
 *
 * Return 0 - if the request was handled
 *	  1 - if the request wasn't handles
 *	  error code on error
 */
static int handle_control_request(struct ds5bridge_hcd *dum_hcd, struct urb *urb,
				  struct usb_ctrlrequest *setup,
				  int *status)
{
	struct ds5bridge_ep		*ep2;
	struct ds5bridge		*dum = dum_hcd->dum;
	int			ret_val = 1;
	unsigned	w_index;
	unsigned	w_value;

	w_index = le16_to_cpu(setup->wIndex);
	w_value = le16_to_cpu(setup->wValue);
	switch (setup->bRequest) {
	case USB_REQ_SET_ADDRESS:
		if (setup->bRequestType != Dev_Request)
			break;
		dum->address = w_value;
		*status = 0;
		dev_dbg(udc_dev(dum), "set_address = %d\n",
				w_value);
		ret_val = 0;
		break;
	case USB_REQ_SET_FEATURE:
		if (setup->bRequestType == Dev_Request) {
			ret_val = 0;
			switch (w_value) {
			case USB_DEVICE_REMOTE_WAKEUP:
				break;
			case USB_DEVICE_B_HNP_ENABLE:
				dum->gadget.b_hnp_enable = 1;
				break;
			case USB_DEVICE_A_HNP_SUPPORT:
				dum->gadget.a_hnp_support = 1;
				break;
			case USB_DEVICE_A_ALT_HNP_SUPPORT:
				dum->gadget.a_alt_hnp_support = 1;
				break;
			case USB_DEVICE_U1_ENABLE:
				if (ds5bridge_hcd_to_hcd(dum_hcd)->speed ==
				    HCD_USB3)
					w_value = USB_DEV_STAT_U1_ENABLED;
				else
					ret_val = -EOPNOTSUPP;
				break;
			case USB_DEVICE_U2_ENABLE:
				if (ds5bridge_hcd_to_hcd(dum_hcd)->speed ==
				    HCD_USB3)
					w_value = USB_DEV_STAT_U2_ENABLED;
				else
					ret_val = -EOPNOTSUPP;
				break;
			case USB_DEVICE_LTM_ENABLE:
				if (ds5bridge_hcd_to_hcd(dum_hcd)->speed ==
				    HCD_USB3)
					w_value = USB_DEV_STAT_LTM_ENABLED;
				else
					ret_val = -EOPNOTSUPP;
				break;
			default:
				ret_val = -EOPNOTSUPP;
			}
			if (ret_val == 0) {
				dum->devstatus |= (1 << w_value);
				*status = 0;
			}
		} else if (setup->bRequestType == Ep_Request) {
			/* endpoint halt */
			ep2 = find_endpoint(dum, w_index);
			if (!ep2 || ep2->ep.name == ep0name) {
				ret_val = -EOPNOTSUPP;
				break;
			}
			ep2->halted = 1;
			ret_val = 0;
			*status = 0;
		}
		break;
	case USB_REQ_CLEAR_FEATURE:
		if (setup->bRequestType == Dev_Request) {
			ret_val = 0;
			switch (w_value) {
			case USB_DEVICE_REMOTE_WAKEUP:
				w_value = USB_DEVICE_REMOTE_WAKEUP;
				break;
			case USB_DEVICE_U1_ENABLE:
				if (ds5bridge_hcd_to_hcd(dum_hcd)->speed ==
				    HCD_USB3)
					w_value = USB_DEV_STAT_U1_ENABLED;
				else
					ret_val = -EOPNOTSUPP;
				break;
			case USB_DEVICE_U2_ENABLE:
				if (ds5bridge_hcd_to_hcd(dum_hcd)->speed ==
				    HCD_USB3)
					w_value = USB_DEV_STAT_U2_ENABLED;
				else
					ret_val = -EOPNOTSUPP;
				break;
			case USB_DEVICE_LTM_ENABLE:
				if (ds5bridge_hcd_to_hcd(dum_hcd)->speed ==
				    HCD_USB3)
					w_value = USB_DEV_STAT_LTM_ENABLED;
				else
					ret_val = -EOPNOTSUPP;
				break;
			default:
				ret_val = -EOPNOTSUPP;
				break;
			}
			if (ret_val == 0) {
				dum->devstatus &= ~(1 << w_value);
				*status = 0;
			}
		} else if (setup->bRequestType == Ep_Request) {
			/* endpoint halt */
			ep2 = find_endpoint(dum, w_index);
			if (!ep2) {
				ret_val = -EOPNOTSUPP;
				break;
			}
			if (!ep2->wedged)
				ep2->halted = 0;
			ret_val = 0;
			*status = 0;
		}
		break;
	case USB_REQ_GET_STATUS:
		if (setup->bRequestType == Dev_InRequest
				|| setup->bRequestType == Intf_InRequest
				|| setup->bRequestType == Ep_InRequest) {
			char *buf;
			/*
			 * device: remote wakeup, selfpowered
			 * interface: nothing
			 * endpoint: halt
			 */
			buf = (char *)urb->transfer_buffer;
			if (urb->transfer_buffer_length > 0) {
				if (setup->bRequestType == Ep_InRequest) {
					ep2 = find_endpoint(dum, w_index);
					if (!ep2) {
						ret_val = -EOPNOTSUPP;
						break;
					}
					buf[0] = ep2->halted;
				} else if (setup->bRequestType ==
					   Dev_InRequest) {
					buf[0] = (u8)dum->devstatus;
				} else
					buf[0] = 0;
			}
			if (urb->transfer_buffer_length > 1)
				buf[1] = 0;
			urb->actual_length = min_t(u32, 2,
				urb->transfer_buffer_length);
			ret_val = 0;
			*status = 0;
		}
		break;
	}
	return ret_val;
}

/*
 * Drive both sides of the transfers; looks like irq handlers to both
 * drivers except that the callbacks are invoked from soft interrupt
 * context.
 */
static enum hrtimer_restart ds5bridge_timer(struct hrtimer *t)
{
	struct ds5bridge_hcd	*dum_hcd = timer_container_of(dum_hcd, t,
							      timer);
	struct ds5bridge		*dum = dum_hcd->dum;
	struct urbp		*urbp, *tmp;
	unsigned long		flags;
	int			limit, total;
	int			i;
	u64			next_deadline_ns = U64_MAX;

	/* simplistic model for one frame's bandwidth */
	/* FIXME: account for transaction and packet overhead */
	switch (dum->gadget.speed) {
	case USB_SPEED_LOW:
		total = 8/*bytes*/ * 12/*packets*/;
		break;
	case USB_SPEED_FULL:
		total = 64/*bytes*/ * 19/*packets*/;
		break;
	case USB_SPEED_HIGH:
		total = 512/*bytes*/ * 13/*packets per uframe*/;
		break;
	case USB_SPEED_SUPER:
		/* Bus speed is 500000 bytes/ms, so use a little less */
		total = 490000;
		break;
	default:	/* Can't happen */
		dev_err(ds5bridge_dev(dum_hcd), "bogus device speed\n");
		total = 0;
		break;
	}

	/* look at each urb queued by the host side driver */
	spin_lock_irqsave(&dum->lock, flags);
	dum_hcd->timer_pending = 0;
	dum_hcd->timer_deadline_ns = 0;

	if (!dum_hcd->udev) {
		dev_err(ds5bridge_dev(dum_hcd),
				"timer fired with no URBs pending?\n");
		spin_unlock_irqrestore(&dum->lock, flags);
		return HRTIMER_NORESTART;
	}
	dum_hcd->next_frame_urbp = NULL;

	for (i = 0; i < DS5BRIDGE_ENDPOINTS; i++) {
		if (!ep_info[i].name)
			break;
		dum->ep[i].already_seen = 0;
	}

restart:
	list_for_each_entry_safe(urbp, tmp, &dum_hcd->urbp_list, urbp_list) {
		struct urb		*urb;
		struct ds5bridge_request	*req;
		u8			address;
		struct ds5bridge_ep		*ep = NULL;
		int			status = -EINPROGRESS;
		bool			periodic;
		u64			now_uframe;
		u64			periodic_uframe;

		/* stop when we reach URBs queued after the timer interrupt */
		if (urbp == dum_hcd->next_frame_urbp)
			break;

		urb = urbp->urb;
		if (urb->unlinked)
			goto return_urb;
		else if (dum_hcd->rh_state != DS5BRIDGE_RH_RUNNING)
			continue;

		/* Used up this frame's bandwidth? */
		if (total <= 0) {
			next_deadline_ns = min(next_deadline_ns,
				ktime_get_ns() + DS5BRIDGE_UFRAME_NSECS);
			continue;
		}

		/* find the gadget's ep for this request (if configured) */
		address = usb_pipeendpoint (urb->pipe);
		if (usb_urb_dir_in(urb))
			address |= USB_DIR_IN;
		ep = find_endpoint(dum, address);
		if (!ep) {
			/* set_configuration() disagreement */
			dev_dbg(ds5bridge_dev(dum_hcd),
				"no ep configured for urb %p\n",
				urb);
			status = -EPROTO;
			goto return_urb;
		}

		if (ep->already_seen)
			continue;
		ep->already_seen = 1;
		periodic = ds5bridge_is_periodic_urb(urb);
		if (periodic) {
			now_uframe = ds5bridge_now_uframe();
			periodic_uframe = ds5bridge_periodic_deadline(
					dum_hcd, urbp);
			if (now_uframe < periodic_uframe) {
				next_deadline_ns = min(next_deadline_ns,
					ds5bridge_uframe_deadline_ns(periodic_uframe));
				continue;
			}
		}
		if (ep == &dum->ep[0] && urb->error_count) {
			ep->setup_stage = 1;	/* a new urb */
			urb->error_count = 0;
		}
		if (ep->halted && !ep->setup_stage) {
			/* NOTE: must not be iso! */
			dev_dbg(ds5bridge_dev(dum_hcd), "ep %s halted, urb %p\n",
					ep->ep.name, urb);
			status = -EPIPE;
			goto return_urb;
		}
		/* FIXME make sure both ends agree on maxpacket */

		/* handle control requests */
		if (ep == &dum->ep[0] && ep->setup_stage) {
			struct usb_ctrlrequest		setup;
			int				value;

			setup = *(struct usb_ctrlrequest *) urb->setup_packet;
			/* paranoia, in case of stale queued data */
			list_for_each_entry(req, &ep->queue, queue) {
				list_del_init(&req->queue);
				req->req.status = -EOVERFLOW;
				dev_dbg(udc_dev(dum), "stale req = %p\n",
						req);

				spin_unlock(&dum->lock);
				usb_gadget_giveback_request(&ep->ep, &req->req);
				spin_lock(&dum->lock);
				ep->already_seen = 0;
				goto restart;
			}

			/* gadget driver never sees set_address or operations
			 * on standard feature flags.  some hardware doesn't
			 * even expose them.
			 */
			ep->last_io = jiffies;
			ep->setup_stage = 0;
			ep->halted = 0;

			value = handle_control_request(dum_hcd, urb, &setup,
						       &status);

			/* gadget driver handles all other requests.  block
			 * until setup() returns; no reentrancy issues etc.
			 */
			if (value > 0) {
				++dum->callback_usage;
				spin_unlock(&dum->lock);
				value = dum->driver->setup(&dum->gadget,
						&setup);
				spin_lock(&dum->lock);
				--dum->callback_usage;

				if (value >= 0) {
					/* no delays (max 64KB data stage) */
					limit = 64*1024;
					goto treat_control_like_bulk;
				}
				/* error, see below */
			}

			if (value < 0) {
				if (value != -EOPNOTSUPP)
					dev_dbg(udc_dev(dum),
						"setup --> %d\n",
						value);
				status = -EPIPE;
				urb->actual_length = 0;
			}

			goto return_urb;
		}

		/* non-control requests */
		limit = total;
		switch (usb_pipetype(urb->pipe)) {
		case PIPE_ISOCHRONOUS:
			limit = max(limit, periodic_bytes(dum, ep));
			ep->last_io = jiffies;
			if (usb_urb_dir_in(urb))
				total -= ds5bridge_transfer_iso_in(dum_hcd, urbp,
						ep, now_uframe, &status);
			else
				total -= ds5bridge_transfer_iso_out(dum_hcd, urbp,
						ep, now_uframe, &status);
			if (status == -EINPROGRESS)
				next_deadline_ns = min(next_deadline_ns,
					ds5bridge_uframe_deadline_ns(urbp->next_uframe));
			break;

		case PIPE_INTERRUPT:
			limit = max(limit, periodic_bytes(dum, ep));
			ep->last_io = jiffies;
			total -= transfer(dum_hcd, urb, ep, limit, &status);
			ds5bridge_advance_interrupt(dum_hcd, urbp,
					ds5bridge_now_uframe());
			if (status == -EINPROGRESS)
				next_deadline_ns = min(next_deadline_ns,
					ds5bridge_uframe_deadline_ns(urbp->next_uframe));
			break;

		default:
treat_control_like_bulk:
			ep->last_io = jiffies;
			total -= transfer(dum_hcd, urb, ep, limit, &status);
			if (status == -EINPROGRESS)
				next_deadline_ns = min(next_deadline_ns,
					ktime_get_ns() + DS5BRIDGE_UFRAME_NSECS);
			break;
		}

		/* incomplete transfer? */
		if (status == -EINPROGRESS)
			continue;

return_urb:
		list_del(&urbp->urbp_list);
		kfree(urbp);
		if (ep)
			ep->already_seen = ep->setup_stage = 0;

		usb_hcd_unlink_urb_from_ep(ds5bridge_hcd_to_hcd(dum_hcd), urb);
		spin_unlock(&dum->lock);
		usb_hcd_giveback_urb(ds5bridge_hcd_to_hcd(dum_hcd), urb, status);
		spin_lock(&dum->lock);

		goto restart;
	}

	if (list_empty(&dum_hcd->urbp_list)) {
		usb_put_dev(dum_hcd->udev);
		dum_hcd->udev = NULL;
	} else if (dum_hcd->rh_state == DS5BRIDGE_RH_RUNNING &&
		   next_deadline_ns != U64_MAX) {
		ds5bridge_schedule_timer(dum_hcd, next_deadline_ns);
	}

	spin_unlock_irqrestore(&dum->lock, flags);

	return HRTIMER_NORESTART;
}

/*-------------------------------------------------------------------------*/

#define PORT_C_MASK \
	((USB_PORT_STAT_C_CONNECTION \
	| USB_PORT_STAT_C_ENABLE \
	| USB_PORT_STAT_C_SUSPEND \
	| USB_PORT_STAT_C_OVERCURRENT \
	| USB_PORT_STAT_C_RESET) << 16)

static int ds5bridge_hub_status(struct usb_hcd *hcd, char *buf)
{
	struct ds5bridge_hcd	*dum_hcd;
	unsigned long		flags;
	int			retval = 0;

	dum_hcd = hcd_to_ds5bridge_hcd(hcd);

	spin_lock_irqsave(&dum_hcd->dum->lock, flags);
	if (!HCD_HW_ACCESSIBLE(hcd))
		goto done;

	if (dum_hcd->resuming && time_after_eq(jiffies, dum_hcd->re_timeout)) {
		dum_hcd->port_status |= (USB_PORT_STAT_C_SUSPEND << 16);
		dum_hcd->port_status &= ~USB_PORT_STAT_SUSPEND;
		set_link_state(dum_hcd);
	}

	if ((dum_hcd->port_status & PORT_C_MASK) != 0) {
		*buf = (1 << 1);
		dev_dbg(ds5bridge_dev(dum_hcd), "port status 0x%08x has changes\n",
				dum_hcd->port_status);
		retval = 1;
		if (dum_hcd->rh_state == DS5BRIDGE_RH_SUSPENDED)
			usb_hcd_resume_root_hub(hcd);
	}
done:
	spin_unlock_irqrestore(&dum_hcd->dum->lock, flags);
	return retval;
}

/* usb 3.0 root hub device descriptor */
static struct {
	struct usb_bos_descriptor bos;
	struct usb_ss_cap_descriptor ss_cap;
} __packed usb3_bos_desc = {

	.bos = {
		.bLength		= USB_DT_BOS_SIZE,
		.bDescriptorType	= USB_DT_BOS,
		.wTotalLength		= cpu_to_le16(sizeof(usb3_bos_desc)),
		.bNumDeviceCaps		= 1,
	},
	.ss_cap = {
		.bLength		= USB_DT_USB_SS_CAP_SIZE,
		.bDescriptorType	= USB_DT_DEVICE_CAPABILITY,
		.bDevCapabilityType	= USB_SS_CAP_TYPE,
		.wSpeedSupported	= cpu_to_le16(USB_5GBPS_OPERATION),
		.bFunctionalitySupport	= ilog2(USB_5GBPS_OPERATION),
	},
};

static inline void
ss_hub_descriptor(struct usb_hub_descriptor *desc)
{
	memset(desc, 0, sizeof *desc);
	desc->bDescriptorType = USB_DT_SS_HUB;
	desc->bDescLength = 12;
	desc->wHubCharacteristics = cpu_to_le16(
			HUB_CHAR_INDV_PORT_LPSM |
			HUB_CHAR_COMMON_OCPM);
	desc->bNbrPorts = 1;
	desc->u.ss.bHubHdrDecLat = 0x04; /* Worst case: 0.4 micro sec*/
	desc->u.ss.DeviceRemovable = 0;
}

static inline void hub_descriptor(struct usb_hub_descriptor *desc)
{
	memset(desc, 0, sizeof *desc);
	desc->bDescriptorType = USB_DT_HUB;
	desc->bDescLength = 9;
	desc->wHubCharacteristics = cpu_to_le16(
			HUB_CHAR_INDV_PORT_LPSM |
			HUB_CHAR_COMMON_OCPM);
	desc->bNbrPorts = 1;
	desc->u.hs.DeviceRemovable[0] = 0;
	desc->u.hs.DeviceRemovable[1] = 0xff;	/* PortPwrCtrlMask */
}

static int ds5bridge_hub_control(
	struct usb_hcd	*hcd,
	u16		typeReq,
	u16		wValue,
	u16		wIndex,
	char		*buf,
	u16		wLength
) {
	struct ds5bridge_hcd *dum_hcd;
	int		retval = 0;
	unsigned long	flags;

	if (!HCD_HW_ACCESSIBLE(hcd))
		return -ETIMEDOUT;

	dum_hcd = hcd_to_ds5bridge_hcd(hcd);

	spin_lock_irqsave(&dum_hcd->dum->lock, flags);
	switch (typeReq) {
	case ClearHubFeature:
		break;
	case ClearPortFeature:
		switch (wValue) {
		case USB_PORT_FEAT_SUSPEND:
			if (hcd->speed == HCD_USB3) {
				dev_dbg(ds5bridge_dev(dum_hcd),
					 "USB_PORT_FEAT_SUSPEND req not "
					 "supported for USB 3.0 roothub\n");
				goto error;
			}
			if (dum_hcd->port_status & USB_PORT_STAT_SUSPEND) {
				/* 20msec resume signaling */
				dum_hcd->resuming = 1;
				dum_hcd->re_timeout = jiffies +
						msecs_to_jiffies(20);
			}
			break;
		case USB_PORT_FEAT_POWER:
			dev_dbg(ds5bridge_dev(dum_hcd), "power-off\n");
			if (hcd->speed == HCD_USB3)
				dum_hcd->port_status &= ~USB_SS_PORT_STAT_POWER;
			else
				dum_hcd->port_status &= ~USB_PORT_STAT_POWER;
			set_link_state(dum_hcd);
			break;
		case USB_PORT_FEAT_ENABLE:
		case USB_PORT_FEAT_C_ENABLE:
		case USB_PORT_FEAT_C_SUSPEND:
			/* Not allowed for USB-3 */
			if (hcd->speed == HCD_USB3)
				goto error;
			fallthrough;
		case USB_PORT_FEAT_C_CONNECTION:
		case USB_PORT_FEAT_C_RESET:
			dum_hcd->port_status &= ~(1 << wValue);
			set_link_state(dum_hcd);
			break;
		default:
		/* Disallow INDICATOR and C_OVER_CURRENT */
			goto error;
		}
		break;
	case GetHubDescriptor:
		if (hcd->speed == HCD_USB3 &&
				(wLength < USB_DT_SS_HUB_SIZE ||
				 wValue != (USB_DT_SS_HUB << 8))) {
			dev_dbg(ds5bridge_dev(dum_hcd),
				"Wrong hub descriptor type for "
				"USB 3.0 roothub.\n");
			goto error;
		}
		if (hcd->speed == HCD_USB3)
			ss_hub_descriptor((struct usb_hub_descriptor *) buf);
		else
			hub_descriptor((struct usb_hub_descriptor *) buf);
		break;

	case DeviceRequest | USB_REQ_GET_DESCRIPTOR:
		if (hcd->speed != HCD_USB3)
			goto error;

		if ((wValue >> 8) != USB_DT_BOS)
			goto error;

		memcpy(buf, &usb3_bos_desc, sizeof(usb3_bos_desc));
		retval = sizeof(usb3_bos_desc);
		break;

	case GetHubStatus:
		*(__le32 *) buf = cpu_to_le32(0);
		break;
	case GetPortStatus:
		if (wIndex != 1)
			retval = -EPIPE;

		/* whoever resets or resumes must GetPortStatus to
		 * complete it!!
		 */
		if (dum_hcd->resuming &&
				time_after_eq(jiffies, dum_hcd->re_timeout)) {
			dum_hcd->port_status |= (USB_PORT_STAT_C_SUSPEND << 16);
			dum_hcd->port_status &= ~USB_PORT_STAT_SUSPEND;
		}
		if ((dum_hcd->port_status & USB_PORT_STAT_RESET) != 0 &&
				time_after_eq(jiffies, dum_hcd->re_timeout)) {
			dum_hcd->port_status |= (USB_PORT_STAT_C_RESET << 16);
			dum_hcd->port_status &= ~USB_PORT_STAT_RESET;
			if (dum_hcd->dum->pullup) {
				dum_hcd->port_status |= USB_PORT_STAT_ENABLE;

				if (hcd->speed < HCD_USB3) {
					switch (dum_hcd->dum->gadget.speed) {
					case USB_SPEED_HIGH:
						dum_hcd->port_status |=
						      USB_PORT_STAT_HIGH_SPEED;
						break;
					case USB_SPEED_LOW:
						dum_hcd->dum->gadget.ep0->
							maxpacket = 8;
						dum_hcd->port_status |=
							USB_PORT_STAT_LOW_SPEED;
						break;
					default:
						break;
					}
				}
			}
		}
		set_link_state(dum_hcd);
		((__le16 *) buf)[0] = cpu_to_le16(dum_hcd->port_status);
		((__le16 *) buf)[1] = cpu_to_le16(dum_hcd->port_status >> 16);
		break;
	case SetHubFeature:
		retval = -EPIPE;
		break;
	case SetPortFeature:
		switch (wValue) {
		case USB_PORT_FEAT_LINK_STATE:
			if (hcd->speed != HCD_USB3) {
				dev_dbg(ds5bridge_dev(dum_hcd),
					 "USB_PORT_FEAT_LINK_STATE req not "
					 "supported for USB 2.0 roothub\n");
				goto error;
			}
			/*
			 * Since this is ds5bridge we don't have an actual link so
			 * there is nothing to do for the SET_LINK_STATE cmd
			 */
			break;
		case USB_PORT_FEAT_U1_TIMEOUT:
		case USB_PORT_FEAT_U2_TIMEOUT:
			/* TODO: add suspend/resume support! */
			if (hcd->speed != HCD_USB3) {
				dev_dbg(ds5bridge_dev(dum_hcd),
					 "USB_PORT_FEAT_U1/2_TIMEOUT req not "
					 "supported for USB 2.0 roothub\n");
				goto error;
			}
			break;
		case USB_PORT_FEAT_SUSPEND:
			/* Applicable only for USB2.0 hub */
			if (hcd->speed == HCD_USB3) {
				dev_dbg(ds5bridge_dev(dum_hcd),
					 "USB_PORT_FEAT_SUSPEND req not "
					 "supported for USB 3.0 roothub\n");
				goto error;
			}
			if (dum_hcd->active) {
				dum_hcd->port_status |= USB_PORT_STAT_SUSPEND;

				/* HNP would happen here; for now we
				 * assume b_bus_req is always true.
				 */
				set_link_state(dum_hcd);
				if (((1 << USB_DEVICE_B_HNP_ENABLE)
						& dum_hcd->dum->devstatus) != 0)
					dev_dbg(ds5bridge_dev(dum_hcd),
							"no HNP yet!\n");
			}
			break;
		case USB_PORT_FEAT_POWER:
			if (hcd->speed == HCD_USB3)
				dum_hcd->port_status |= USB_SS_PORT_STAT_POWER;
			else
				dum_hcd->port_status |= USB_PORT_STAT_POWER;
			set_link_state(dum_hcd);
			break;
		case USB_PORT_FEAT_BH_PORT_RESET:
			/* Applicable only for USB3.0 hub */
			if (hcd->speed != HCD_USB3) {
				dev_dbg(ds5bridge_dev(dum_hcd),
					 "USB_PORT_FEAT_BH_PORT_RESET req not "
					 "supported for USB 2.0 roothub\n");
				goto error;
			}
			fallthrough;
		case USB_PORT_FEAT_RESET:
			if (!(dum_hcd->port_status & USB_PORT_STAT_CONNECTION))
				break;
			/* if it's already enabled, disable */
			if (hcd->speed == HCD_USB3) {
				dum_hcd->port_status =
					(USB_SS_PORT_STAT_POWER |
					 USB_PORT_STAT_CONNECTION |
					 USB_PORT_STAT_RESET);
			} else {
				dum_hcd->port_status &= ~(USB_PORT_STAT_ENABLE
					| USB_PORT_STAT_LOW_SPEED
					| USB_PORT_STAT_HIGH_SPEED);
				dum_hcd->port_status |= USB_PORT_STAT_RESET;
			}
			/*
			 * We want to reset device status. All but the
			 * Self powered feature
			 */
			dum_hcd->dum->devstatus &=
				(1 << USB_DEVICE_SELF_POWERED);
			/*
			 * FIXME USB3.0: what is the correct reset signaling
			 * interval? Is it still 50msec as for HS?
			 */
			dum_hcd->re_timeout = jiffies + msecs_to_jiffies(50);
			set_link_state(dum_hcd);
			break;
		case USB_PORT_FEAT_C_CONNECTION:
		case USB_PORT_FEAT_C_RESET:
		case USB_PORT_FEAT_C_ENABLE:
		case USB_PORT_FEAT_C_SUSPEND:
			/* Not allowed for USB-3, and ignored for USB-2 */
			if (hcd->speed == HCD_USB3)
				goto error;
			break;
		default:
		/* Disallow TEST, INDICATOR, and C_OVER_CURRENT */
			goto error;
		}
		break;
	case GetPortErrorCount:
		if (hcd->speed != HCD_USB3) {
			dev_dbg(ds5bridge_dev(dum_hcd),
				 "GetPortErrorCount req not "
				 "supported for USB 2.0 roothub\n");
			goto error;
		}
		/* We'll always return 0 since this is a ds5bridge hub */
		*(__le32 *) buf = cpu_to_le32(0);
		break;
	case SetHubDepth:
		if (hcd->speed != HCD_USB3) {
			dev_dbg(ds5bridge_dev(dum_hcd),
				 "SetHubDepth req not supported for "
				 "USB 2.0 roothub\n");
			goto error;
		}
		break;
	default:
		dev_dbg(ds5bridge_dev(dum_hcd),
			"hub control req%04x v%04x i%04x l%d\n",
			typeReq, wValue, wIndex, wLength);
error:
		/* "protocol stall" on error */
		retval = -EPIPE;
	}
	spin_unlock_irqrestore(&dum_hcd->dum->lock, flags);

	if ((dum_hcd->port_status & PORT_C_MASK) != 0)
		usb_hcd_poll_rh_status(hcd);
	return retval;
}

static int ds5bridge_bus_suspend(struct usb_hcd *hcd)
{
	struct ds5bridge_hcd *dum_hcd = hcd_to_ds5bridge_hcd(hcd);

	dev_dbg(&hcd->self.root_hub->dev, "%s\n", __func__);

	spin_lock_irq(&dum_hcd->dum->lock);
	dum_hcd->rh_state = DS5BRIDGE_RH_SUSPENDED;
	set_link_state(dum_hcd);
	hcd->state = HC_STATE_SUSPENDED;
	spin_unlock_irq(&dum_hcd->dum->lock);
	return 0;
}

static int ds5bridge_bus_resume(struct usb_hcd *hcd)
{
	struct ds5bridge_hcd *dum_hcd = hcd_to_ds5bridge_hcd(hcd);
	int rc = 0;

	dev_dbg(&hcd->self.root_hub->dev, "%s\n", __func__);

	spin_lock_irq(&dum_hcd->dum->lock);
	if (!HCD_HW_ACCESSIBLE(hcd)) {
		rc = -ESHUTDOWN;
	} else {
		dum_hcd->rh_state = DS5BRIDGE_RH_RUNNING;
		set_link_state(dum_hcd);
		if (!list_empty(&dum_hcd->urbp_list))
			ds5bridge_schedule_timer(dum_hcd, ktime_get_ns());
		hcd->state = HC_STATE_RUNNING;
	}
	spin_unlock_irq(&dum_hcd->dum->lock);
	return rc;
}

/*-------------------------------------------------------------------------*/

static inline ssize_t show_urb(char *buf, size_t size, struct urb *urb)
{
	int ep = usb_pipeendpoint(urb->pipe);

	return scnprintf(buf, size,
		"urb/%p %s ep%d%s%s len %d/%d\n",
		urb,
		({ char *s;
		switch (urb->dev->speed) {
		case USB_SPEED_LOW:
			s = "ls";
			break;
		case USB_SPEED_FULL:
			s = "fs";
			break;
		case USB_SPEED_HIGH:
			s = "hs";
			break;
		case USB_SPEED_SUPER:
			s = "ss";
			break;
		default:
			s = "?";
			break;
		 } s; }),
		ep, ep ? (usb_urb_dir_in(urb) ? "in" : "out") : "",
		({ char *s; \
		switch (usb_pipetype(urb->pipe)) { \
		case PIPE_CONTROL: \
			s = ""; \
			break; \
		case PIPE_BULK: \
			s = "-bulk"; \
			break; \
		case PIPE_INTERRUPT: \
			s = "-int"; \
			break; \
		default: \
			s = "-iso"; \
			break; \
		} s; }),
		urb->actual_length, urb->transfer_buffer_length);
}

static ssize_t urbs_show(struct device *dev, struct device_attribute *attr,
		char *buf)
{
	struct usb_hcd		*hcd = dev_get_drvdata(dev);
	struct ds5bridge_hcd	*dum_hcd = hcd_to_ds5bridge_hcd(hcd);
	struct urbp		*urbp;
	size_t			size = 0;
	unsigned long		flags;

	spin_lock_irqsave(&dum_hcd->dum->lock, flags);
	list_for_each_entry(urbp, &dum_hcd->urbp_list, urbp_list) {
		size_t		temp;

		temp = show_urb(buf, PAGE_SIZE - size, urbp->urb);
		buf += temp;
		size += temp;
	}
	spin_unlock_irqrestore(&dum_hcd->dum->lock, flags);

	return size;
}
static DEVICE_ATTR_RO(urbs);

static ssize_t bandwidth_rejections_show(struct device *dev,
		struct device_attribute *attr, char *buf)
{
	struct usb_hcd *hcd = dev_get_drvdata(dev);
	struct ds5bridge_hcd *dum_hcd = hcd_to_ds5bridge_hcd(hcd);
	unsigned long flags;
	u64 rejections;

	spin_lock_irqsave(&dum_hcd->dum->lock, flags);
	rejections = dum_hcd->bandwidth_rejections;
	spin_unlock_irqrestore(&dum_hcd->dum->lock, flags);
	return sysfs_emit(buf, "%llu\n", rejections);
}
static DEVICE_ATTR_RO(bandwidth_rejections);

static int ds5bridge_start_ss(struct ds5bridge_hcd *dum_hcd)
{
	hrtimer_setup(&dum_hcd->timer, ds5bridge_timer, CLOCK_MONOTONIC,
		      HRTIMER_MODE_ABS_SOFT);
	dum_hcd->rh_state = DS5BRIDGE_RH_RUNNING;
	dum_hcd->stream_en_ep = 0;
	INIT_LIST_HEAD(&dum_hcd->urbp_list);
	ds5bridge_hcd_to_hcd(dum_hcd)->power_budget = POWER_BUDGET_3;
	ds5bridge_hcd_to_hcd(dum_hcd)->state = HC_STATE_RUNNING;
	ds5bridge_hcd_to_hcd(dum_hcd)->uses_new_polling = 1;
#ifdef CONFIG_USB_OTG
	ds5bridge_hcd_to_hcd(dum_hcd)->self.otg_port = 1;
#endif
	return 0;

	/* FIXME 'urbs' should be a per-device thing, maybe in usbcore */
	return device_create_file(ds5bridge_dev(dum_hcd), &dev_attr_urbs);
}

static int ds5bridge_start(struct usb_hcd *hcd)
{
	struct ds5bridge_hcd	*dum_hcd = hcd_to_ds5bridge_hcd(hcd);
	int			rc;

	/*
	 * HOST side init ... we emulate a root hub that'll only ever
	 * talk to one device (the gadget side).  Also appears in sysfs,
	 * just like more familiar pci-based HCDs.
	 */
	if (!usb_hcd_is_primary_hcd(hcd))
		return ds5bridge_start_ss(dum_hcd);

	spin_lock_init(&dum_hcd->dum->lock);
	hrtimer_setup(&dum_hcd->timer, ds5bridge_timer, CLOCK_MONOTONIC,
		      HRTIMER_MODE_ABS_SOFT);
	dum_hcd->rh_state = DS5BRIDGE_RH_RUNNING;

	INIT_LIST_HEAD(&dum_hcd->urbp_list);

	hcd->power_budget = POWER_BUDGET;
	hcd->state = HC_STATE_RUNNING;
	hcd->uses_new_polling = 1;

#ifdef CONFIG_USB_OTG
	hcd->self.otg_port = 1;
#endif

	/* FIXME these diagnostics should be per-device rather than per-HCD. */
	rc = device_create_file(ds5bridge_dev(dum_hcd), &dev_attr_urbs);
	if (rc)
		return rc;
	rc = device_create_file(ds5bridge_dev(dum_hcd),
			&dev_attr_bandwidth_rejections);
	if (rc)
		device_remove_file(ds5bridge_dev(dum_hcd), &dev_attr_urbs);
	return rc;
}

static void ds5bridge_stop(struct usb_hcd *hcd)
{
	struct ds5bridge_hcd	*dum_hcd = hcd_to_ds5bridge_hcd(hcd);

	hrtimer_cancel(&dum_hcd->timer);
	dum_hcd->timer_pending = 0;
	dum_hcd->timer_deadline_ns = 0;
	device_remove_file(ds5bridge_dev(dum_hcd),
			   &dev_attr_bandwidth_rejections);
	device_remove_file(ds5bridge_dev(dum_hcd), &dev_attr_urbs);
	dev_info(ds5bridge_dev(dum_hcd), "stopped\n");
}

/*-------------------------------------------------------------------------*/

static int ds5bridge_h_get_frame(struct usb_hcd *hcd)
{
	return ds5bridge_g_get_frame(NULL);
}

static int ds5bridge_setup(struct usb_hcd *hcd)
{
	struct ds5bridge *dum;

	dum = *((void **)dev_get_platdata(hcd->self.controller));
	hcd->self.sg_tablesize = ~0;
	if (usb_hcd_is_primary_hcd(hcd)) {
		dum->hs_hcd = hcd_to_ds5bridge_hcd(hcd);
		dum->hs_hcd->dum = dum;
		/*
		 * Mark the first roothub as being USB 2.0.
		 * The USB 3.0 roothub will be registered later by
		 * ds5bridge_hcd_probe()
		 */
		hcd->speed = HCD_USB2;
		hcd->self.root_hub->speed = USB_SPEED_HIGH;
	} else {
		dum->ss_hcd = hcd_to_ds5bridge_hcd(hcd);
		dum->ss_hcd->dum = dum;
		hcd->speed = HCD_USB3;
		hcd->self.root_hub->speed = USB_SPEED_SUPER;
	}
	return 0;
}

/* Change a group of bulk endpoints to support multiple stream IDs */
static int ds5bridge_alloc_streams(struct usb_hcd *hcd, struct usb_device *udev,
	struct usb_host_endpoint **eps, unsigned int num_eps,
	unsigned int num_streams, gfp_t mem_flags)
{
	struct ds5bridge_hcd *dum_hcd = hcd_to_ds5bridge_hcd(hcd);
	unsigned long flags;
	int max_stream;
	int ret_streams = num_streams;
	unsigned int index;
	unsigned int i;

	if (!num_eps)
		return -EINVAL;

	spin_lock_irqsave(&dum_hcd->dum->lock, flags);
	for (i = 0; i < num_eps; i++) {
		index = ds5bridge_get_ep_idx(&eps[i]->desc);
		if ((1 << index) & dum_hcd->stream_en_ep) {
			ret_streams = -EINVAL;
			goto out;
		}
		max_stream = usb_ss_max_streams(&eps[i]->ss_ep_comp);
		if (!max_stream) {
			ret_streams = -EINVAL;
			goto out;
		}
		if (max_stream < ret_streams) {
			dev_dbg(ds5bridge_dev(dum_hcd), "Ep 0x%x only supports %u "
					"stream IDs.\n",
					eps[i]->desc.bEndpointAddress,
					max_stream);
			ret_streams = max_stream;
		}
	}

	for (i = 0; i < num_eps; i++) {
		index = ds5bridge_get_ep_idx(&eps[i]->desc);
		dum_hcd->stream_en_ep |= 1 << index;
		set_max_streams_for_pipe(dum_hcd,
				usb_endpoint_num(&eps[i]->desc), ret_streams);
	}
out:
	spin_unlock_irqrestore(&dum_hcd->dum->lock, flags);
	return ret_streams;
}

/* Reverts a group of bulk endpoints back to not using stream IDs. */
static int ds5bridge_free_streams(struct usb_hcd *hcd, struct usb_device *udev,
	struct usb_host_endpoint **eps, unsigned int num_eps,
	gfp_t mem_flags)
{
	struct ds5bridge_hcd *dum_hcd = hcd_to_ds5bridge_hcd(hcd);
	unsigned long flags;
	int ret;
	unsigned int index;
	unsigned int i;

	spin_lock_irqsave(&dum_hcd->dum->lock, flags);
	for (i = 0; i < num_eps; i++) {
		index = ds5bridge_get_ep_idx(&eps[i]->desc);
		if (!((1 << index) & dum_hcd->stream_en_ep)) {
			ret = -EINVAL;
			goto out;
		}
	}

	for (i = 0; i < num_eps; i++) {
		index = ds5bridge_get_ep_idx(&eps[i]->desc);
		dum_hcd->stream_en_ep &= ~(1 << index);
		set_max_streams_for_pipe(dum_hcd,
				usb_endpoint_num(&eps[i]->desc), 0);
	}
	ret = 0;
out:
	spin_unlock_irqrestore(&dum_hcd->dum->lock, flags);
	return ret;
}

static struct hc_driver ds5bridge_hcd = {
	.description =		(char *) driver_name,
	.product_desc =		"ds5bridge virtual host controller",
	.hcd_priv_size =	sizeof(struct ds5bridge_hcd),

	.reset =		ds5bridge_setup,
	.start =		ds5bridge_start,
	.stop =			ds5bridge_stop,

	.urb_enqueue =		ds5bridge_urb_enqueue,
	.urb_dequeue =		ds5bridge_urb_dequeue,

	.get_frame_number =	ds5bridge_h_get_frame,

	.hub_status_data =	ds5bridge_hub_status,
	.hub_control =		ds5bridge_hub_control,
	.bus_suspend =		ds5bridge_bus_suspend,
	.bus_resume =		ds5bridge_bus_resume,

	.alloc_streams =	ds5bridge_alloc_streams,
	.free_streams =		ds5bridge_free_streams,
	.add_endpoint =	ds5bridge_add_endpoint,
	.drop_endpoint =	ds5bridge_drop_endpoint,
	.check_bandwidth =	ds5bridge_check_bandwidth,
	.reset_bandwidth =	ds5bridge_reset_bandwidth,
};

static int ds5bridge_hcd_probe(struct platform_device *pdev)
{
	struct ds5bridge		*dum;
	struct usb_hcd		*hs_hcd;
	struct usb_hcd		*ss_hcd;
	int			retval;

	dev_info(&pdev->dev, "%s, driver " DRIVER_VERSION "\n", driver_desc);
	dum = *((void **)dev_get_platdata(&pdev->dev));

	if (mod_data.is_super_speed)
		ds5bridge_hcd.flags = HCD_USB3 | HCD_SHARED;
	else if (mod_data.is_high_speed)
		ds5bridge_hcd.flags = HCD_USB2;
	else
		ds5bridge_hcd.flags = HCD_USB11;
	if (ds5bridge_should_fail(DS5BRIDGE_FAIL_HCD_ALLOC))
		hs_hcd = NULL;
	else
		hs_hcd = usb_create_hcd(&ds5bridge_hcd, &pdev->dev,
					dev_name(&pdev->dev));
	if (!hs_hcd)
		return -ENOMEM;
	hs_hcd->has_tt = 1;

	if (ds5bridge_should_fail(DS5BRIDGE_FAIL_HCD_ADD))
		retval = -ENOMEM;
	else
		retval = usb_add_hcd(hs_hcd, 0, 0);
	if (retval)
		goto put_usb2_hcd;

	if (mod_data.is_super_speed) {
		ss_hcd = usb_create_shared_hcd(&ds5bridge_hcd, &pdev->dev,
					dev_name(&pdev->dev), hs_hcd);
		if (!ss_hcd) {
			retval = -ENOMEM;
			goto dealloc_usb2_hcd;
		}

		retval = usb_add_hcd(ss_hcd, 0, 0);
		if (retval)
			goto put_usb3_hcd;
	}
	return 0;

put_usb3_hcd:
	usb_put_hcd(ss_hcd);
dealloc_usb2_hcd:
	usb_remove_hcd(hs_hcd);
put_usb2_hcd:
	usb_put_hcd(hs_hcd);
	dum->hs_hcd = dum->ss_hcd = NULL;
	return retval;
}

static void ds5bridge_hcd_remove(struct platform_device *pdev)
{
	struct ds5bridge		*dum;

	dum = hcd_to_ds5bridge_hcd(platform_get_drvdata(pdev))->dum;

	if (dum->ss_hcd) {
		usb_remove_hcd(ds5bridge_hcd_to_hcd(dum->ss_hcd));
		usb_put_hcd(ds5bridge_hcd_to_hcd(dum->ss_hcd));
	}

	usb_remove_hcd(ds5bridge_hcd_to_hcd(dum->hs_hcd));
	usb_put_hcd(ds5bridge_hcd_to_hcd(dum->hs_hcd));

	dum->hs_hcd = NULL;
	dum->ss_hcd = NULL;
}

static int ds5bridge_hcd_suspend(struct platform_device *pdev, pm_message_t state)
{
	struct usb_hcd		*hcd;
	struct ds5bridge_hcd	*dum_hcd;
	int			rc = 0;

	dev_dbg(&pdev->dev, "%s\n", __func__);

	hcd = platform_get_drvdata(pdev);
	dum_hcd = hcd_to_ds5bridge_hcd(hcd);
	if (dum_hcd->rh_state == DS5BRIDGE_RH_RUNNING) {
		dev_warn(&pdev->dev, "Root hub isn't suspended!\n");
		rc = -EBUSY;
	} else
		clear_bit(HCD_FLAG_HW_ACCESSIBLE, &hcd->flags);
	return rc;
}

static int ds5bridge_hcd_resume(struct platform_device *pdev)
{
	struct usb_hcd		*hcd;

	dev_dbg(&pdev->dev, "%s\n", __func__);

	hcd = platform_get_drvdata(pdev);
	set_bit(HCD_FLAG_HW_ACCESSIBLE, &hcd->flags);
	usb_hcd_poll_rh_status(hcd);
	return 0;
}

static struct platform_driver ds5bridge_hcd_driver = {
	.probe		= ds5bridge_hcd_probe,
	.remove		= ds5bridge_hcd_remove,
	.suspend	= ds5bridge_hcd_suspend,
	.resume		= ds5bridge_hcd_resume,
	.driver		= {
		.name	= driver_name,
	},
};

/*-------------------------------------------------------------------------*/
#define DS5BRIDGE_CONTROLLER_COUNT	1
static struct platform_device *the_udc_pdev[DS5BRIDGE_CONTROLLER_COUNT];
static struct platform_device *the_hcd_pdev[DS5BRIDGE_CONTROLLER_COUNT];

int __init ds5bridge_controller_init(unsigned int fail_step)
{
	int	retval = -ENOMEM;
	int	i;
	struct	ds5bridge *dum[DS5BRIDGE_CONTROLLER_COUNT] = {};

	pending_init_fail_step = fail_step;

	if (usb_disabled())
		return -ENODEV;

	for (i = 0; i < mod_data.num; i++) {
		if (ds5bridge_should_fail(DS5BRIDGE_FAIL_HCD_PLATFORM_ALLOC))
			the_hcd_pdev[i] = NULL;
		else
			the_hcd_pdev[i] = platform_device_alloc(driver_name, i);
		if (!the_hcd_pdev[i]) {
			i--;
			while (i >= 0)
				platform_device_put(the_hcd_pdev[i--]);
			return retval;
		}
	}
	for (i = 0; i < mod_data.num; i++) {
		if (ds5bridge_should_fail(DS5BRIDGE_FAIL_UDC_PLATFORM_ALLOC))
			the_udc_pdev[i] = NULL;
		else
			the_udc_pdev[i] = platform_device_alloc(gadget_name, i);
		if (!the_udc_pdev[i]) {
			i--;
			while (i >= 0)
				platform_device_put(the_udc_pdev[i--]);
			goto err_alloc_udc;
		}
	}
	for (i = 0; i < mod_data.num; i++) {
		if (ds5bridge_should_fail(DS5BRIDGE_FAIL_CONTROLLER_ALLOC))
			dum[i] = NULL;
		else
			dum[i] = kzalloc(sizeof(struct ds5bridge), GFP_KERNEL);
		if (!dum[i]) {
			retval = -ENOMEM;
			goto err_add_pdata;
		}
		if (ds5bridge_should_fail(DS5BRIDGE_FAIL_HCD_PLATFORM_DATA))
			retval = -ENOMEM;
		else
			retval = platform_device_add_data(the_hcd_pdev[i], &dum[i],
						  sizeof(void *));
		if (retval)
			goto err_add_pdata;
		if (ds5bridge_should_fail(DS5BRIDGE_FAIL_UDC_PLATFORM_DATA))
			retval = -ENOMEM;
		else
			retval = platform_device_add_data(the_udc_pdev[i], &dum[i],
						  sizeof(void *));
		if (retval)
			goto err_add_pdata;
	}

	if (ds5bridge_should_fail(DS5BRIDGE_FAIL_HCD_DRIVER_REGISTER))
		retval = -ENOMEM;
	else
		retval = platform_driver_register(&ds5bridge_hcd_driver);
	if (retval < 0)
		goto err_add_pdata;
	if (ds5bridge_should_fail(DS5BRIDGE_FAIL_UDC_DRIVER_REGISTER))
		retval = -ENOMEM;
	else
		retval = platform_driver_register(&ds5bridge_udc_driver);
	if (retval < 0)
		goto err_register_udc_driver;

	for (i = 0; i < mod_data.num; i++) {
		if (ds5bridge_should_fail(DS5BRIDGE_FAIL_HCD_DEVICE_ADD))
			retval = -ENOMEM;
		else
			retval = platform_device_add(the_hcd_pdev[i]);
		if (retval < 0) {
			i--;
			while (i >= 0)
				platform_device_del(the_hcd_pdev[i--]);
			goto err_add_hcd;
		}
	}
	for (i = 0; i < mod_data.num; i++) {
		if (!dum[i]->hs_hcd ||
				(!dum[i]->ss_hcd && mod_data.is_super_speed)) {
			/*
			 * The hcd was added successfully but its probe
			 * function failed for some reason.
			 */
			retval = -EINVAL;
			goto err_add_udc;
		}
	}

	for (i = 0; i < mod_data.num; i++) {
		if (ds5bridge_should_fail(DS5BRIDGE_FAIL_UDC_DEVICE_ADD))
			retval = -ENOMEM;
		else
			retval = platform_device_add(the_udc_pdev[i]);
		if (retval < 0) {
			i--;
			while (i >= 0)
				platform_device_del(the_udc_pdev[i--]);
			goto err_add_udc;
		}
	}

	for (i = 0; i < mod_data.num; i++) {
		if (!platform_get_drvdata(the_udc_pdev[i])) {
			/*
			 * The udc was added successfully but its probe
			 * function failed for some reason.
			 */
			retval = -EINVAL;
			goto err_probe_udc;
		}
	}
	if (pending_init_fail_step != DS5BRIDGE_FAIL_NONE) {
		pr_err("ds5bridge_vhci: initialization failure point %u was not reached\n",
		       pending_init_fail_step);
		retval = -EINVAL;
		goto err_probe_udc;
	}
	return retval;

err_probe_udc:
	for (i = 0; i < mod_data.num; i++)
		platform_device_del(the_udc_pdev[i]);
err_add_udc:
	for (i = 0; i < mod_data.num; i++)
		platform_device_del(the_hcd_pdev[i]);
err_add_hcd:
	platform_driver_unregister(&ds5bridge_udc_driver);
err_register_udc_driver:
	platform_driver_unregister(&ds5bridge_hcd_driver);
err_add_pdata:
	for (i = 0; i < mod_data.num; i++)
		kfree(dum[i]);
	for (i = 0; i < mod_data.num; i++)
		platform_device_put(the_udc_pdev[i]);
err_alloc_udc:
	for (i = 0; i < mod_data.num; i++)
		platform_device_put(the_hcd_pdev[i]);
	return retval;
}

void __exit ds5bridge_controller_exit(void)
{
	int i;

	for (i = 0; i < mod_data.num; i++) {
		struct ds5bridge *dum;

		dum = *((void **)dev_get_platdata(&the_udc_pdev[i]->dev));

		platform_device_unregister(the_udc_pdev[i]);
		platform_device_unregister(the_hcd_pdev[i]);
		kfree(dum);
	}
	platform_driver_unregister(&ds5bridge_udc_driver);
	platform_driver_unregister(&ds5bridge_hcd_driver);
}

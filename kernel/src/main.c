// SPDX-License-Identifier: GPL-2.0-only

#include <linux/init.h>
#include <linux/module.h>
#include <linux/errno.h>
#include <linux/stringify.h>

#include "ds5bridge_vhci.h"
#include "internal.h"

static unsigned int abi_version __ro_after_init = DS5BRIDGE_VHCI_ABI_VERSION;
static unsigned int init_fail_step __ro_after_init;

static int ds5bridge_vhci_reject_abi_write(const char *value,
					   const struct kernel_param *parameter)
{
	(void)value;
	(void)parameter;
	return -EPERM;
}

static const struct kernel_param_ops ds5bridge_vhci_abi_ops = {
	.set = ds5bridge_vhci_reject_abi_write,
	.get = param_get_uint,
};

module_param_cb(abi_version, &ds5bridge_vhci_abi_ops, &abi_version, 0444);
MODULE_PARM_DESC(abi_version, "userspace/kernel control ABI version");
module_param(init_fail_step, uint, 0444);
MODULE_PARM_DESC(init_fail_step,
		 "one-shot controller initialization failure point (test only, 0-13)");

static int __init ds5bridge_vhci_init(void)
{
	int ret;

	if (init_fail_step > DS5BRIDGE_FAIL_MAX)
		return -EINVAL;

	ret = ds5bridge_controller_init(init_fail_step);
	if (ret) {
		pr_err("ds5bridge_vhci: controller initialization failed: %d\n",
		       ret);
		return ret;
	}

	pr_info("ds5bridge_vhci: controller registered (ABI %u, stage %u)\n",
		abi_version, DS5BRIDGE_VHCI_IMPLEMENTATION_STAGE);
	return 0;
}

static void __exit ds5bridge_vhci_exit(void)
{
	ds5bridge_controller_exit();
	pr_info("ds5bridge_vhci: controller unregistered\n");
}

module_init(ds5bridge_vhci_init);
module_exit(ds5bridge_vhci_exit);

MODULE_DESCRIPTION("Optional ds5bridge virtual USB host and gadget controller");
MODULE_AUTHOR("David Brownell, Alan Stern, ds5bridge contributors");
MODULE_LICENSE("GPL");
MODULE_VERSION(DS5BRIDGE_VHCI_MODULE_VERSION);
MODULE_INFO(ds5bridge_abi, __stringify(DS5BRIDGE_VHCI_ABI_VERSION));
MODULE_INFO(ds5bridge_stage,
	    __stringify(DS5BRIDGE_VHCI_IMPLEMENTATION_STAGE));
MODULE_INFO(ds5bridge_init_failpoints,
	    __stringify(DS5BRIDGE_INIT_FAILPOINT_MAX));
MODULE_INFO(ds5bridge_upstream_commit, DS5BRIDGE_VHCI_UPSTREAM_COMMIT);

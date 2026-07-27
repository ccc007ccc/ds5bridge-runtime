// SPDX-License-Identifier: GPL-2.0-only

#include <linux/init.h>
#include <linux/module.h>
#include <linux/errno.h>
#include <linux/stringify.h>

#include "ds5bridge_vhci.h"

static unsigned int abi_version __ro_after_init = DS5BRIDGE_VHCI_ABI_VERSION;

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

static int __init ds5bridge_vhci_init(void)
{
	pr_info("ds5bridge_vhci: lifecycle skeleton loaded (ABI %u)\n",
		abi_version);
	return 0;
}

static void __exit ds5bridge_vhci_exit(void)
{
	pr_info("ds5bridge_vhci: lifecycle skeleton unloaded\n");
}

module_init(ds5bridge_vhci_init);
module_exit(ds5bridge_vhci_exit);

MODULE_DESCRIPTION("Optional ds5bridge virtual USB controller backend");
MODULE_AUTHOR("ds5bridge contributors");
MODULE_LICENSE("GPL");
MODULE_VERSION(DS5BRIDGE_VHCI_MODULE_VERSION);
MODULE_INFO(ds5bridge_abi, __stringify(DS5BRIDGE_VHCI_ABI_VERSION));

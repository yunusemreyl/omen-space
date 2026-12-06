// SPDX-License-Identifier: GPL-2.0-or-later
/*
 * hp-omen-extra - companion driver for HP Omen/Victus RGB lighting.
 *
 * The in-tree hp-wmi driver owns the platform, thermal, fan and hotkey WMI
 * interface.  This module only complements it where hp-wmi does not yet expose
 * hardware:
 *
 *   - zoned keyboard backlight through led-class-multicolor;
 *   - front lightbar through led-class-multicolor;
 *   - the Windows-key lock platform attribute.
 *
 * WMI RGB writes are coalesced with a short delayed_work so a multi-zone frame
 * results in one color-table update instead of one WMI call per zone.
 *
 * Copyright (C) 2024 Yunus Emre YILMAZ <yunusemreyl>
 */

#define pr_fmt(fmt) KBUILD_MODNAME ": " fmt

#include <linux/acpi.h>
#include <linux/bitops.h>
#include <linux/dmi.h>
#include <linux/errno.h>
#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/led-class-multicolor.h>
#include <linux/leds.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/namei.h>
#include <linux/platform_device.h>
#include <linux/slab.h>
#include <linux/string.h>
#include <linux/suspend.h>
#include <linux/types.h>
#include <linux/wmi.h>
#include <linux/workqueue.h>

MODULE_AUTHOR("Yunus Emre <yunusemreyl>");
MODULE_DESCRIPTION("HP Omen/Victus RGB companion driver");
MODULE_LICENSE("GPL");
MODULE_SOFTDEP("pre: hp-wmi");

/* Do not claim the WMI GUID: hp-wmi owns the WMI driver binding. */
#define HPWMI_BIOS_GUID		"5FB7F034-2C63-45E9-BE91-3D44E2C707E4"
#define HPWMI_SEC_SIGNATURE	0x55434553U	/* "SECU" */

#define HPWMI_BACKLIGHT_CMD	0x20009
#define HPWMI_GAMING_KEY_CMD	0x2000B
#define HPWMI_GM_CMD		0x20008

#define HPWMI_KBD_TYPE_QUERY	0x2B
#define HPWMI_COLOR_GET_QUERY	0x02
#define HPWMI_COLOR_SET_QUERY	0x03
#define HPWMI_BRIGHTNESS_GET_QUERY	0x04
#define HPWMI_BRIGHTNESS_SET_QUERY	0x05
#define HPWMI_LIGHTBAR_GET_QUERY	0x0A
#define HPWMI_LIGHTBAR_SET_QUERY	0x0B

#define HP_OMEN_COLOR_TABLE_SIZE	128
#define HP_OMEN_COLOR_OFFSET		0x19
#define HP_OMEN_RGB_CHANNELS		3
#define HP_OMEN_MAX_ZONES		8
#define HP_OMEN_LIGHTBAR_ZONES		4

#define HP_OMEN_LED_MAX_BRIGHTNESS	255
#define HP_OMEN_BACKLIGHT_ON		0xE4
#define HP_OMEN_BACKLIGHT_OFF		0x64
#define HP_OMEN_RGB_BATCH_MS		12
#define HP_OMEN_WMI_INPUT_MIN		512

struct bios_args {
	u32 signature;
	u32 command;
	u32 commandtype;
	u32 datasize;
	u8 data[];
};

struct bios_return {
	u32 sigpass;
	u32 return_code;
};

static DEFINE_MUTEX(hp_omen_wmi_lock);
static struct workqueue_struct *hp_omen_rgb_wq;

static int hp_omen_encode_outsize(int outsize)
{
	if (outsize > 4096)
		return -EINVAL;
	if (outsize > 1024)
		return 5;
	if (outsize > 128)
		return 4;
	if (outsize > 4)
		return 3;
	if (outsize > 0)
		return 2;
	return 1;
}

/*
 * Invoke the HP BIOS WMI method directly.  hp-wmi keeps ownership of the WMI
 * GUID, but the firmware interface is shared and serialized by hp_omen_wmi_lock.
 */
static int hp_omen_query(int commandtype, u32 command,
			 void *buffer, int insize, int outsize)
{
	struct acpi_buffer input, output = { ACPI_ALLOCATE_BUFFER, NULL };
	struct bios_args *args;
	struct bios_return *bios_return;
	union acpi_object *obj;
	acpi_status status;
	int method_id, actual_insize, ret = 0;
	size_t args_size;

	method_id = hp_omen_encode_outsize(outsize);
	if (method_id < 0)
		return method_id;

	actual_insize = max_t(int, insize, 128);
	args_size = struct_size(args, data, actual_insize);
	if (args_size < HP_OMEN_WMI_INPUT_MIN)
		args_size = HP_OMEN_WMI_INPUT_MIN;
	args = kzalloc(args_size, GFP_KERNEL);
	if (!args)
		return -ENOMEM;

	args->signature = HPWMI_SEC_SIGNATURE;
	args->command = command;
	args->commandtype = commandtype;
	args->datasize = insize ? insize : 4;
	if (insize > 0)
		memcpy(args->data, buffer, insize);

	input.length = args_size;
	input.pointer = args;

	mutex_lock(&hp_omen_wmi_lock);
	status = wmi_evaluate_method(HPWMI_BIOS_GUID, 0, method_id,
				     &input, &output);
	mutex_unlock(&hp_omen_wmi_lock);
	if (ACPI_FAILURE(status)) {
		pr_debug("WMI cmd 0x%x type 0x%x failed: %s\n",
			 command, commandtype, acpi_format_exception(status));
		ret = -EIO;
		goto out;
	}

	obj = output.pointer;
	if (!obj || obj->type != ACPI_TYPE_BUFFER ||
	    obj->buffer.length < sizeof(*bios_return)) {
		ret = -EPROTO;
		goto out;
	}

	bios_return = (struct bios_return *)obj->buffer.pointer;
	if (bios_return->return_code) {
		ret = (bios_return->return_code >= 0x02 &&
		       bios_return->return_code <= 0x05) ?
			-EOPNOTSUPP : -EIO;
		pr_debug("WMI cmd 0x%x type 0x%x returned BIOS error 0x%x\n",
			 command, commandtype, bios_return->return_code);
		goto out;
	}

	if (outsize > 0) {
		if (outsize > obj->buffer.length - sizeof(*bios_return)) {
			ret = -EPROTO;
			goto out;
		}
		memcpy(buffer, (u8 *)obj->buffer.pointer + sizeof(*bios_return),
		       outsize);
	}

out:
	kfree(output.pointer);
	kfree(args);
	return ret;
}

static int hp_omen_read_color_table(u8 table[HP_OMEN_COLOR_TABLE_SIZE],
				    bool use_lightbar_query)
{
	int commandtype = use_lightbar_query ? HPWMI_LIGHTBAR_GET_QUERY :
					   HPWMI_COLOR_GET_QUERY;

	return hp_omen_query(commandtype, HPWMI_BACKLIGHT_CMD, table,
			     HP_OMEN_COLOR_TABLE_SIZE,
			     HP_OMEN_COLOR_TABLE_SIZE);
}

static int hp_omen_write_color_table(const u8 table[HP_OMEN_COLOR_TABLE_SIZE],
				     bool use_lightbar_query)
{
	u8 input[HP_OMEN_COLOR_TABLE_SIZE];
	u8 status[4];
	int commandtype = use_lightbar_query ? HPWMI_LIGHTBAR_SET_QUERY :
					   HPWMI_COLOR_SET_QUERY;

	memcpy(input, table, sizeof(input));

	return hp_omen_query(commandtype, HPWMI_BACKLIGHT_CMD, input,
			     sizeof(input), sizeof(status));
}

static int hp_omen_read_brightness(u8 *raw)
{
	u8 value[4] = { 0 };
	int ret;

	ret = hp_omen_query(HPWMI_BRIGHTNESS_GET_QUERY, HPWMI_BACKLIGHT_CMD,
			    value, sizeof(value), sizeof(value));
	if (ret)
		return ret;

	*raw = value[0];
	return 0;
}

static int hp_omen_write_brightness(u8 raw)
{
	u8 value[4] = { raw, 0, 0, 0 };

	return hp_omen_query(HPWMI_BRIGHTNESS_SET_QUERY, HPWMI_BACKLIGHT_CMD,
			     value, sizeof(value), 0);
}

static bool hp_omen_brightness_is_on(u8 raw)
{
	return raw & BIT(7);
}

static bool hp_omen_board_is_reversed(void)
{
	const char *board = dmi_get_system_info(DMI_BOARD_NAME);

	return board && (!strcmp(board, "8EEF") || !strcmp(board, "8EDD") ||
			 !strcmp(board, "8EEC"));
}

static bool hp_omen_board_is_8e9a(void)
{
	const char *board = dmi_get_system_info(DMI_BOARD_NAME);

	return board && !strcmp(board, "8E9A");
}

static bool hp_omen_board_in_list(const char *const *boards, size_t count)
{
	const char *board = dmi_get_system_info(DMI_BOARD_NAME);
	size_t i;

	if (!board)
		return false;

	for (i = 0; i < count; i++)
		if (!strcmp(board, boards[i]))
			return true;

	return false;
}

static bool hp_omen_board_is_per_key(void)
{
	static const char *const boards[] = {
		"8D41", "8D42", "8D87", "8D88", "8E9A", "8E9F",
	};

	return hp_omen_board_in_list(boards, ARRAY_SIZE(boards));
}

static bool hp_omen_board_is_per_key_lightbar(void)
{
	static const char *const boards[] = {
		"8D41", "8D42", "8D88", "8E9A", "8E9F",
	};

	return hp_omen_board_in_list(boards, ARRAY_SIZE(boards));
}

static unsigned int hp_omen_keyboard_wmi_index(unsigned int zones,
					       unsigned int logical)
{
	if (zones == 1 || zones == HP_OMEN_MAX_ZONES)
		return logical;

	if (hp_omen_board_is_reversed()) {
		static const unsigned int reversed[4] = { 1, 2, 3, 0 };

		return reversed[logical];
	}

	/* left, center, right, wasd -> hardware 2, 1, 0, 3 */
	static const unsigned int normal[4] = { 2, 1, 0, 3 };

	return normal[logical];
}

static unsigned int hp_omen_lightbar_wmi_index(unsigned int logical)
{
	if (!hp_omen_board_is_8e9a())
		return logical;

	/* 8E9A wires logical segments 0 and 2 in reverse order. */
	return logical == 0 ? 2 : logical == 2 ? 0 : logical;
}

struct hp_omen_rgb;

struct hp_omen_zone {
	struct led_classdev_mc mc;
	struct mc_subled subleds[HP_OMEN_RGB_CHANNELS];
	struct hp_omen_rgb *rgb;
	unsigned int logical_index;
	unsigned int wmi_index;
	unsigned int effective_brightness;
};

struct hp_omen_rgb {
	/* protects table, dirty mask and hardware brightness state */
	struct mutex lock;
	struct delayed_work work;
	struct platform_device *pdev;
	u8 table[HP_OMEN_COLOR_TABLE_SIZE];
	unsigned long dirty;
	unsigned int zone_count;
	unsigned int registered;
	bool table_valid;
	bool keyboard;
	bool hardware_on;
	bool hardware_full;
	bool use_lightbar_query;
	bool suspended;
	bool initialized;
	struct hp_omen_zone zones[HP_OMEN_MAX_ZONES];
};

struct hp_omen_extra {
	struct platform_device *pdev;
	struct hp_omen_rgb keyboard;
	struct hp_omen_rgb lightbar;
};

static void hp_omen_rgb_remove(struct hp_omen_rgb *rgb);

static unsigned int hp_omen_zone_count;
module_param_named(zone_count, hp_omen_zone_count, uint, 0444);
MODULE_PARM_DESC(zone_count,
		 "Keyboard zone count override: 0=auto, 1=single, 4=zoned, 8=unvalidated");

static void hp_omen_schedule_flush(struct hp_omen_rgb *rgb)
{
	if (hp_omen_rgb_wq)
		mod_delayed_work(hp_omen_rgb_wq, &rgb->work,
				 msecs_to_jiffies(HP_OMEN_RGB_BATCH_MS));
}

static int hp_omen_zone_brightness_set(struct led_classdev *led_cdev,
				       enum led_brightness brightness)
{
	struct led_classdev_mc *mcled = lcdev_to_mccdev(led_cdev);
	struct hp_omen_zone *zone = container_of(mcled, struct hp_omen_zone, mc);
	struct hp_omen_rgb *rgb = zone->rgb;

	mutex_lock(&rgb->lock);
	if (zone->effective_brightness == 0 && brightness > 0) {
		/* Force a brightness resync on an explicit off -> on transition. */
		rgb->hardware_on = false;
		rgb->hardware_full = false;
	}
	zone->effective_brightness = brightness;
	led_mc_calc_color_components(mcled, brightness);
	rgb->dirty |= BIT(zone->logical_index);
	if (!rgb->suspended)
		hp_omen_schedule_flush(rgb);
	mutex_unlock(&rgb->lock);

	return 0;
}

static bool hp_omen_keyboard_any_on(struct hp_omen_rgb *rgb)
{
	unsigned int i;

	for (i = 0; i < rgb->zone_count; i++) {
		if (rgb->zones[i].effective_brightness > 0)
			return true;
	}

	return false;
}

static void hp_omen_color_to_table(struct hp_omen_rgb *rgb,
				   struct hp_omen_zone *zone)
{
	unsigned int offset = HP_OMEN_COLOR_OFFSET +
			     zone->wmi_index * HP_OMEN_RGB_CHANNELS;
	u8 *slot = &rgb->table[offset];
	unsigned int channel;

	for (channel = 0; channel < HP_OMEN_RGB_CHANNELS; channel++)
		slot[channel] = zone->subleds[channel].brightness;

	if (!rgb->keyboard && slot[0] == 0xff && slot[1] == 0xff &&
	    slot[2] == 0xff) {
		/* Preserve the old lightbar-safe pure-white workaround. */
		slot[2] = 0xfe;
	}
}

static void hp_omen_rgb_work(struct work_struct *work)
{
	struct delayed_work *dwork = to_delayed_work(work);
	struct hp_omen_rgb *rgb = container_of(dwork, struct hp_omen_rgb, work);
	bool want_on = true;
	bool have_dirty;
	unsigned int i;
	int ret;

	mutex_lock(&rgb->lock);

	if (rgb->keyboard) {
		want_on = hp_omen_keyboard_any_on(rgb);

		/*
		 * Turning the panel on first prevents a short visible flash of
		 * the previous frame when userspace updates brightness and color.
		 */
		if (want_on && (!rgb->hardware_on || !rgb->hardware_full)) {
			ret = hp_omen_write_brightness(HP_OMEN_BACKLIGHT_ON);
			if (!ret) {
				rgb->hardware_on = true;
				rgb->hardware_full = true;
			} else {
				dev_warn_ratelimited(&rgb->pdev->dev,
						     "failed to enable backlight: %d\n",
						     ret);
			}
		}
	}

	have_dirty = rgb->dirty;
	if (have_dirty && (!rgb->keyboard || want_on)) {
		if (!rgb->table_valid) {
			ret = hp_omen_read_color_table(rgb->table, rgb->use_lightbar_query);
			if (ret) {
				dev_warn_ratelimited(&rgb->pdev->dev,
						     "failed to read %s color table: %d\n",
						     rgb->keyboard ? "keyboard" : "lightbar",
						     ret);
				goto out;
			}
			rgb->table_valid = true;
		}

		for (i = 0; i < rgb->zone_count; i++)
			hp_omen_color_to_table(rgb, &rgb->zones[i]);

		ret = hp_omen_write_color_table(rgb->table, rgb->use_lightbar_query);
		if (ret) {
			rgb->table_valid = false;
			dev_warn_ratelimited(&rgb->pdev->dev,
					     "failed to write %s colors: %d\n",
					     rgb->keyboard ? "keyboard" : "lightbar",
					     ret);
			goto out;
		}

		rgb->dirty = 0;
	}

	if (rgb->keyboard && !want_on && rgb->hardware_on) {
		ret = hp_omen_write_brightness(HP_OMEN_BACKLIGHT_OFF);
		if (!ret) {
			rgb->hardware_on = false;
			rgb->hardware_full = false;
		} else {
			dev_warn_ratelimited(&rgb->pdev->dev,
					     "failed to disable backlight: %d\n",
					     ret);
		}
	}

out:
	mutex_unlock(&rgb->lock);
}

static int hp_omen_register_one_led(struct hp_omen_rgb *rgb,
				    struct hp_omen_zone *zone,
				    const char *label, unsigned int logical,
				    unsigned int wmi_index, bool on)
{
	struct led_init_data init = {
		.default_label = label,
		.devicename = "hp",
	};
	unsigned int channel;
	int ret;

	zone->rgb = rgb;
	zone->logical_index = logical;
	zone->wmi_index = wmi_index;
	zone->effective_brightness = on ? HP_OMEN_LED_MAX_BRIGHTNESS : 0;

	for (channel = 0; channel < HP_OMEN_RGB_CHANNELS; channel++) {
		struct mc_subled *subled = &zone->subleds[channel];
		unsigned int offset = HP_OMEN_COLOR_OFFSET +
				      wmi_index * HP_OMEN_RGB_CHANNELS + channel;

		subled->color_index = channel == 0 ? LED_COLOR_ID_RED :
				      channel == 1 ? LED_COLOR_ID_GREEN :
						     LED_COLOR_ID_BLUE;
		subled->channel = channel;
		subled->intensity = rgb->table[offset];
	}

	zone->mc.num_colors = HP_OMEN_RGB_CHANNELS;
	zone->mc.subled_info = zone->subleds;
	zone->mc.led_cdev.color = LED_COLOR_ID_RGB;
	zone->mc.led_cdev.flags = LED_CORE_SUSPENDRESUME |
				 LED_REJECT_NAME_CONFLICT;
	zone->mc.led_cdev.max_brightness = HP_OMEN_LED_MAX_BRIGHTNESS;
	zone->mc.led_cdev.brightness = on ? HP_OMEN_LED_MAX_BRIGHTNESS : 0;
	zone->mc.led_cdev.brightness_set_blocking =
		hp_omen_zone_brightness_set;

	led_mc_calc_color_components(&zone->mc, zone->mc.led_cdev.brightness);

	ret = devm_led_classdev_multicolor_register_ext(&rgb->pdev->dev,
							&zone->mc, &init);
	if (!ret)
		rgb->registered++;

	return ret;
}

static int hp_omen_register_keyboard_leds(struct hp_omen_rgb *rgb)
{
	static const char *const four_zone_labels[] = {
		":kbd_zoned_backlight-left",
		":kbd_zoned_backlight-center",
		":kbd_zoned_backlight-right",
		":kbd_zoned_backlight-wasd",
	};
	unsigned int zone;
	int ret;

	for (zone = 0; zone < rgb->zone_count; zone++) {
		char label[64];
		unsigned int wmi_index;

		if (rgb->zone_count == 1)
			strscpy(label, ":kbd_backlight", sizeof(label));
		else if (rgb->zone_count == 4)
			strscpy(label, four_zone_labels[zone], sizeof(label));
		else
			snprintf(label, sizeof(label),
				 ":kbd_zoned_backlight-%u", zone);

		wmi_index = hp_omen_keyboard_wmi_index(rgb->zone_count, zone);
		ret = hp_omen_register_one_led(rgb, &rgb->zones[zone], label,
					       zone, wmi_index, rgb->hardware_on);
		if (ret) {
			dev_err(&rgb->pdev->dev,
				"failed to register keyboard LED %s: %d\n",
				label, ret);
			return ret;
		}
	}

	return 0;
}

static int hp_omen_register_lightbar_leds(struct hp_omen_rgb *rgb)
{
	unsigned int zone;
	int ret;

	for (zone = 0; zone < HP_OMEN_LIGHTBAR_ZONES; zone++) {
		char label[64];
		unsigned int wmi_index = hp_omen_lightbar_wmi_index(zone);

		snprintf(label, sizeof(label), ":lightbar-%u", zone);
		ret = hp_omen_register_one_led(rgb, &rgb->zones[zone], label,
					       zone, wmi_index, true);
		if (ret) {
			dev_err(&rgb->pdev->dev,
				"failed to register lightbar LED %s: %d\n",
				label, ret);
			return ret;
		}
	}

	return 0;
}

static void hp_omen_rgb_init_state(struct hp_omen_rgb *rgb,
				   struct platform_device *pdev, bool keyboard)
{
	memset(rgb, 0, sizeof(*rgb));
	mutex_init(&rgb->lock);
	INIT_DELAYED_WORK(&rgb->work, hp_omen_rgb_work);
	rgb->pdev = pdev;
	rgb->keyboard = keyboard;
	rgb->hardware_on = false;
	rgb->hardware_full = false;
	rgb->initialized = true;
}

static const struct dmi_system_id hp_omen_single_zone_boards[];

static int hp_omen_keyboard_init(struct hp_omen_extra *priv)
{
	struct hp_omen_rgb *rgb = &priv->keyboard;
	u8 info[4] = { 0 };
	u8 kbd_type[4] = { 0 };
	u8 raw = 0;
	unsigned int zones = hp_omen_zone_count;
	bool probed;
	int ret;

	if (zones != 0 && zones != 1 && zones != 4 && zones != 8) {
		dev_err(&priv->pdev->dev,
			"invalid zone_count=%u (expected 0, 1, 4 or 8)\n",
			zones);
		return -EINVAL;
	}

	hp_omen_rgb_init_state(rgb, priv->pdev, true);

	ret = hp_omen_query(0x01, HPWMI_BACKLIGHT_CMD, info, sizeof(info),
			    sizeof(info));
	if (!ret)
		dev_info(&priv->pdev->dev,
			 "keyboard probe lm01=0x%02x 0x%02x 0x%02x 0x%02x\n",
			 info[0], info[1], info[2], info[3]);
	else
		dev_dbg(&priv->pdev->dev, "keyboard LM01 probe failed: %d\n", ret);
	probed = !ret;

	ret = hp_omen_query(HPWMI_KBD_TYPE_QUERY, HPWMI_GM_CMD, kbd_type,
			    sizeof(kbd_type), sizeof(kbd_type));
	if (!ret) {
		probed = true;
		dev_info(&priv->pdev->dev, "keyboard type gm2b=0x%02x\n",
			 kbd_type[0]);
	} else {
		dev_dbg(&priv->pdev->dev,
			"keyboard GM2B probe failed: %d\n", ret);
	}

	if (zones == 0) {
		if (dmi_check_system(hp_omen_single_zone_boards))
			zones = 1;
		else if (kbd_type[0] == 0x02 || (info[0] & BIT(0)))
			zones = 4;
		else if (probed)
			zones = 1;
		else
			zones = 4;
	}
	if (zones == HP_OMEN_MAX_ZONES)
		dev_warn(&priv->pdev->dev,
			 "zone_count=8 is experimental and unvalidated on real hardware\n");
	rgb->zone_count = zones;

	ret = hp_omen_read_color_table(rgb->table, false);
	if (ret) {
		dev_info(&priv->pdev->dev,
			 "WMI keyboard RGB unavailable: %d\n", ret);
		return ret;
	}
	rgb->table_valid = true;

	if (!hp_omen_read_brightness(&raw)) {
		rgb->hardware_on = hp_omen_brightness_is_on(raw);
		rgb->hardware_full = rgb->hardware_on &&
				    (raw & GENMASK(6, 0)) == 0x64;
	} else {
		dev_dbg(&priv->pdev->dev,
			"brightness probe failed; will enable on first use\n");
	}

	ret = hp_omen_register_keyboard_leds(rgb);
	if (ret)
		return ret;

	dev_info(&priv->pdev->dev,
		 "registered %u keyboard RGB zone(s) under /sys/class/leds\n",
		 zones);
	return 0;
}

static int hp_omen_lightbar_init(struct hp_omen_extra *priv)
{
	struct hp_omen_rgb *rgb = &priv->lightbar;
	int ret;

	if (hp_omen_board_is_per_key() &&
	    !hp_omen_board_is_per_key_lightbar())
		return -ENODEV;

	hp_omen_rgb_init_state(rgb, priv->pdev, false);
	rgb->zone_count = HP_OMEN_LIGHTBAR_ZONES;
	/*
	 * Per-key OMEN MAX boards use the normal color table (0x02/0x03) for
	 * the front lightbar; other boards use the dedicated LM0A/LM0B query.
	 */
	rgb->use_lightbar_query = !hp_omen_board_is_per_key_lightbar();

	ret = hp_omen_read_color_table(rgb->table, rgb->use_lightbar_query);
	if (ret) {
		dev_dbg(&priv->pdev->dev, "WMI lightbar unavailable: %d\n", ret);
		return ret;
	}
	rgb->table_valid = true;

	ret = hp_omen_register_lightbar_leds(rgb);
	if (ret)
		return ret;

	dev_info(&priv->pdev->dev,
		 "registered %u lightbar RGB zone(s) under /sys/class/leds\n",
		 HP_OMEN_LIGHTBAR_ZONES);
	return 0;
}

static void hp_omen_rgb_remove(struct hp_omen_rgb *rgb)
{
	unsigned int i;

	if (!rgb->initialized)
		return;

	for (i = 0; i < rgb->registered; i++)
		devm_led_classdev_multicolor_unregister(&rgb->pdev->dev,
							&rgb->zones[i].mc);
	rgb->registered = 0;

	cancel_delayed_work_sync(&rgb->work);
	mutex_destroy(&rgb->lock);
	rgb->initialized = false;
}

static struct hp_omen_extra *hp_omen_extra;
static struct notifier_block hp_omen_pm_nb;
static bool hp_omen_pm_registered;

static void hp_omen_rgb_suspend(struct hp_omen_rgb *rgb)
{
	bool turn_off;

	if (!rgb->initialized)
		return;

	mutex_lock(&rgb->lock);
	rgb->suspended = true;
	turn_off = rgb->keyboard && rgb->hardware_on;
	mutex_unlock(&rgb->lock);

	cancel_delayed_work_sync(&rgb->work);

	if (turn_off && !hp_omen_write_brightness(HP_OMEN_BACKLIGHT_OFF)) {
		mutex_lock(&rgb->lock);
		rgb->hardware_on = false;
		rgb->hardware_full = false;
		mutex_unlock(&rgb->lock);
	}
}

static void hp_omen_rgb_resume(struct hp_omen_rgb *rgb)
{
	if (!rgb->initialized || !rgb->registered)
		return;

	mutex_lock(&rgb->lock);
	rgb->suspended = false;
	rgb->hardware_on = false;
	rgb->hardware_full = false;
	rgb->table_valid = false;
	rgb->dirty = BIT(rgb->zone_count) - 1;
	mutex_unlock(&rgb->lock);

	hp_omen_schedule_flush(rgb);
}

static int hp_omen_pm_notify(struct notifier_block *nb, unsigned long action,
			     void *data)
{
	struct hp_omen_extra *priv = hp_omen_extra;

	(void)nb;
	(void)data;
	if (!priv)
		return NOTIFY_DONE;

	switch (action) {
	case PM_SUSPEND_PREPARE:
		hp_omen_rgb_suspend(&priv->keyboard);
		hp_omen_rgb_suspend(&priv->lightbar);
		break;
	case PM_POST_SUSPEND:
		hp_omen_rgb_resume(&priv->keyboard);
		hp_omen_rgb_resume(&priv->lightbar);
		break;
	}

	return NOTIFY_OK;
}

/* ── gaming key / Windows-key lock platform attribute ── */
static ssize_t win_lock_show(struct device *dev, struct device_attribute *attr,
			     char *buf)
{
	u8 data = 0;
	int ret;

	ret = hp_omen_query(0, HPWMI_GAMING_KEY_CMD, &data, sizeof(data),
			    sizeof(data));
	if (ret)
		return ret == -EOPNOTSUPP ? -ENODEV : ret;

	return sysfs_emit(buf, "%d\n", (data & BIT(0)) ? 1 : 0);
}

static ssize_t win_lock_store(struct device *dev, struct device_attribute *attr,
			      const char *buf, size_t count)
{
	unsigned int value;
	u8 data;
	int ret;

	if (kstrtouint(buf, 10, &value))
		return -EINVAL;
	if (value > 1)
		return -EINVAL;

	data = value ? 1 : 0;
	ret = hp_omen_query(0, HPWMI_GAMING_KEY_CMD, &data, sizeof(data), 0);

	return ret ? ret : count;
}

static DEVICE_ATTR_RW(win_lock);

static struct attribute *hp_omen_extra_attrs[] = {
	&dev_attr_win_lock.attr,
	NULL,
};
ATTRIBUTE_GROUPS(hp_omen_extra);

static bool hp_omen_native_kbd_led_exists(void)
{
	static const char *const known[] = {
		"hp::kbd_backlight",
		"hp::kbd_zoned_backlight-left",
		"hp::kbd_zoned_backlight-center",
		"hp::kbd_zoned_backlight-right",
		"hp::kbd_zoned_backlight-wasd",
	};
	char name[64];
	struct path path;
	unsigned int i;
	int ret;

	for (i = 0; i < ARRAY_SIZE(known); i++) {
		snprintf(name, sizeof(name), "/sys/class/leds/%s", known[i]);
		ret = kern_path(name, LOOKUP_FOLLOW, &path);
		if (!ret) {
			path_put(&path);
			return true;
		}
	}

	for (i = 0; i < HP_OMEN_MAX_ZONES; i++) {
		snprintf(name, sizeof(name), "/sys/class/leds/hp::kbd_zoned_backlight-%u", i);
		ret = kern_path(name, LOOKUP_FOLLOW, &path);
		if (!ret) {
			path_put(&path);
			return true;
		}

		snprintf(name, sizeof(name), "/sys/class/leds/hp::kbd_backlight-%u", i);
		ret = kern_path(name, LOOKUP_FOLLOW, &path);
		if (!ret) {
			path_put(&path);
			return true;
		}
	}

	return false;
}

static const struct dmi_system_id hp_omen_no_wmi_rgb_boards[] __initconst = {
	{
		/* 8EDF: USB-HID keyboard; probing 0x20009 kills the EC rail. */
		.matches = { DMI_MATCH(DMI_BOARD_NAME, "8EDF") },
	},
	{}
};

static const struct dmi_system_id hp_omen_single_zone_boards[] __initconst = {
	{ .matches = { DMI_MATCH(DMI_BOARD_NAME, "8BD4") } },
	{ .matches = { DMI_MATCH(DMI_BOARD_NAME, "8D07") } },
	{ .matches = { DMI_MATCH(DMI_BOARD_NAME, "8DCF") } },
	{}
};

static int __init hp_omen_extra_init(void)
{
	struct platform_device *pdev;
	struct hp_omen_extra *priv;
	int ret;

	if (dmi_check_system(hp_omen_no_wmi_rgb_boards)) {
		pr_info("board uses non-WMI keyboard backlight; skipping\n");
		return -ENODEV;
	}

	if (!wmi_has_guid(HPWMI_BIOS_GUID)) {
		pr_info("HP WMI BIOS GUID not found\n");
		return -ENODEV;
	}

	hp_omen_rgb_wq = alloc_ordered_workqueue("hp_omen_rgb", WQ_MEM_RECLAIM);
	if (!hp_omen_rgb_wq)
		return -ENOMEM;

	pdev = platform_device_alloc("hp-omen-extra", PLATFORM_DEVID_NONE);
	if (!pdev) {
		ret = -ENOMEM;
		goto err_destroy_wq;
	}

	/* Make win_lock visible atomically with the platform device uevent. */
	pdev->dev.groups = hp_omen_extra_groups;

	ret = platform_device_add(pdev);
	if (ret) {
		platform_device_put(pdev);
		goto err_destroy_wq;
	}

	priv = devm_kzalloc(&pdev->dev, sizeof(*priv), GFP_KERNEL);
	if (!priv) {
		platform_device_unregister(pdev);
		ret = -ENOMEM;
		goto err_destroy_wq;
	}

	priv->pdev = pdev;
	platform_set_drvdata(pdev, priv);
	hp_omen_extra = priv;

	if (hp_omen_board_is_per_key()) {
		dev_info(&pdev->dev,
			 "per-key HID keyboard; skipping WMI keyboard RGB\n");
	} else if (hp_omen_native_kbd_led_exists()) {
		dev_info(&pdev->dev,
			 "hp-wmi already owns keyboard LEDs; yielding keyboard control\n");
	} else {
		ret = hp_omen_keyboard_init(priv);
		if (ret) {
			hp_omen_rgb_remove(&priv->keyboard);
			dev_info(&pdev->dev,
				 "keyboard RGB not registered: %d\n", ret);
		}
	}

	ret = hp_omen_lightbar_init(priv);
	if (ret) {
		hp_omen_rgb_remove(&priv->lightbar);
		dev_dbg(&pdev->dev, "lightbar RGB not registered: %d\n", ret);
	}

	hp_omen_pm_nb.notifier_call = hp_omen_pm_notify;
	ret = register_pm_notifier(&hp_omen_pm_nb);
	if (ret)
		dev_warn(&pdev->dev, "failed to register PM notifier: %d\n", ret);
	else
		hp_omen_pm_registered = true;

	dev_info(&pdev->dev, "RGB companion driver loaded\n");
	return 0;

err_destroy_wq:
	destroy_workqueue(hp_omen_rgb_wq);
	hp_omen_rgb_wq = NULL;
	return ret;
}

static void __exit hp_omen_extra_exit(void)
{
	struct hp_omen_extra *priv = hp_omen_extra;

	if (!priv) {
		if (hp_omen_rgb_wq) {
			destroy_workqueue(hp_omen_rgb_wq);
			hp_omen_rgb_wq = NULL;
		}
		return;
	}

	if (hp_omen_pm_registered) {
		unregister_pm_notifier(&hp_omen_pm_nb);
		hp_omen_pm_registered = false;
	}

	hp_omen_rgb_remove(&priv->keyboard);
	hp_omen_rgb_remove(&priv->lightbar);
	platform_device_unregister(priv->pdev);
	hp_omen_extra = NULL;
	destroy_workqueue(hp_omen_rgb_wq);
	hp_omen_rgb_wq = NULL;

	pr_info("RGB companion driver unloaded\n");
}

module_init(hp_omen_extra_init);
module_exit(hp_omen_extra_exit);

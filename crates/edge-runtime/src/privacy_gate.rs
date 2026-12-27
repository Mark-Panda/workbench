use image::{Rgb, RgbImage};
use shared_protocol::PrunedUiNode;

/// 只处理原生控件树可识别的区域；不是通用 OCR，也不是实时视频过滤器。
pub fn visual_privacy_enabled() -> bool {
    std::env::var("WORKBENCH_EDGE_VISUAL_PRIVACY").as_deref() == Ok("true")
}

pub fn is_sensitive_ui_node(node: &PrunedUiNode) -> bool {
    const SENSITIVE_KEYWORDS: &[&str] = &[
        "password",
        "passwd",
        "pwd",
        "pin_code",
        "pincode",
        "passcode",
        "securetextfield",
        "axsecuretextfield",
        "secret",
        "api_key",
        "apikey",
        "access_token",
        "private_key",
        "cvv",
        "cvc",
        "银行卡",
        "卡号",
        "身份证",
        "密码",
        "口令",
        "验证码",
        "短信码",
        "交易密码",
        "支付密码",
        "账户余额",
        "可用余额",
    ];

    [
        &node.role,
        &node.text,
        &node.content_desc,
        &node.resource_id,
    ]
    .into_iter()
    .any(|value| {
        let lower = value.to_ascii_lowercase();
        let digits: String = value.chars().filter(char::is_ascii_digit).collect();
        SENSITIVE_KEYWORDS.iter().any(|kw| lower.contains(kw))
            || (digits.len() == 11 && digits.starts_with('1'))
            || (16..=19).contains(&digits.len())
    })
}

pub fn scrub_ui_tree(ui_tree: &mut [PrunedUiNode]) {
    for node in ui_tree.iter_mut().filter(|node| is_sensitive_ui_node(node)) {
        node.text = "[已脱敏]".to_string();
        node.content_desc.clear();
        node.resource_id.clear();
    }
}

/// 按采集时的坐标空间保守投影，先遮挡再缩放、压缩和计算 dHash。
pub fn redact_capture_pixels(
    rgb: &mut RgbImage,
    tree_dimensions: (u32, u32),
    ui_tree: &[PrunedUiNode],
) -> Result<(), &'static str> {
    let (tree_w, tree_h) = tree_dimensions;
    let (w, h) = rgb.dimensions();
    if ui_tree.is_empty() || tree_w == 0 || tree_h == 0 || w == 0 || h == 0 {
        return Err("visual privacy: no usable control tree for this capture");
    }
    let image_ratio = f64::from(w) / f64::from(h);
    let tree_ratio = f64::from(tree_w) / f64::from(tree_h);
    if (image_ratio / tree_ratio - 1.0).abs() > 0.01 {
        return Err("visual privacy: image and control tree have different aspect ratios");
    }

    for node in ui_tree.iter().filter(|node| is_sensitive_ui_node(node)) {
        let [left, top, right, bottom] = node.bounds;
        if right <= left || bottom <= top || left >= tree_w || top >= tree_h {
            return Err("visual privacy: sensitive control has no usable bounds");
        }
        let floor =
            |value, pixels, units| (u64::from(value) * u64::from(pixels) / u64::from(units)) as u32;
        let ceil = |value, pixels, units| {
            (u64::from(value) * u64::from(pixels)).div_ceil(u64::from(units)) as u32
        };
        let x1 = floor(left, w, tree_w).saturating_sub(4);
        let y1 = floor(top, h, tree_h).saturating_sub(4);
        let x2 = ceil(right.min(tree_w), w, tree_w).saturating_add(4).min(w);
        let y2 = ceil(bottom.min(tree_h), h, tree_h).saturating_add(4).min(h);
        for py in y1..y2 {
            for px in x1..x2 {
                rgb.put_pixel(px, py, Rgb([24, 24, 27]));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_password_box_pixels_locally_before_cloud_egress() {
        // 构造纯白 200x100 测试图像
        let mut white = RgbImage::from_pixel(400, 200, Rgb([255, 255, 255]));

        let mut nodes = vec![
            PrunedUiNode {
                ref_id: "e1".to_string(),
                role: "AXSecureTextField".to_string(),
                text: "登录密码".to_string(),
                content_desc: String::new(),
                resource_id: "input_password".to_string(),
                clickable: true,
                bounds: [20, 20, 120, 50],
                center_x: 0.35,
                center_y: 0.35,
            },
            PrunedUiNode {
                ref_id: "e2".to_string(),
                role: "Button".to_string(),
                text: "确认提交".to_string(),
                content_desc: String::new(),
                resource_id: "btn_submit".to_string(),
                clickable: true,
                bounds: [140, 60, 190, 90],
                center_x: 0.82,
                center_y: 0.75,
            },
        ];

        assert!(redact_capture_pixels(&mut white, (200, 100), &[]).is_err());
        assert!(redact_capture_pixels(&mut white, (100, 200), &nodes).is_err());
        assert_eq!(*white.get_pixel(120, 70), Rgb([255, 255, 255]));
        redact_capture_pixels(&mut white, (200, 100), &nodes).unwrap();
        assert_eq!(*white.get_pixel(120, 70), Rgb([24, 24, 27]));
        assert_eq!(*white.get_pixel(330, 150), Rgb([255, 255, 255]));
        scrub_ui_tree(&mut nodes);
        assert_eq!(nodes[0].text, "[已脱敏]");
        assert!(nodes[0].resource_id.is_empty());
        assert_eq!(nodes[1].text, "确认提交");
    }
}

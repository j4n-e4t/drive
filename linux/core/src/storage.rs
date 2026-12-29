use crate::dav::Dav;
use crate::error::{Result, fail};
use reqwest::Method;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quota { pub used: i64, pub total: i64 }

impl Quota {
    pub fn summary(&self) -> String {
        let usage = storage_size(self.used);
        if self.total > 0 { format!("{usage} of {}", storage_size(self.total)) } else { format!("{usage} used") }
    }
}

/// Nextcloud labels powers of 1024 as KB, MB, GB, etc.
pub fn storage_size(bytes: i64) -> String {
    let mut value = bytes as f64;
    let mut unit = "B";
    for next in ["KB", "MB", "GB", "TB", "PB", "EB"] {
        if value < 1024.0 { break; }
        value /= 1024.0;
        unit = next;
    }
    let number = format!("{value:.1}");
    let number = number.strip_suffix(".0").unwrap_or(&number);
    match number.len() - number.find('.').map_or(0, |dot| number.len() - dot) {
        4 => format!("{},{} {unit}", &number[..1], &number[1..]),
        _ => format!("{number} {unit}"),
    }
}

/// 1234567 as 1,234,567.
pub fn grouped(number: usize) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (position, digit) in digits.chars().enumerate() {
        if position > 0 && (digits.len() - position).is_multiple_of(3) { text.push(','); }
        text.push(digit);
    }
    text
}

impl Dav {
    pub async fn avatar(&self) -> Result<Vec<u8>> {
        let request = self.signed(Method::GET, self.server_url(&["index.php", "avatar", &self.account.user, "128"])?)?;
        self.read(request, &[200]).await
    }

    pub async fn quota(&self) -> Result<Quota> {
        let user = self.current_user().await?;
        let number = |key: &str| {
            let value = &user["quota"][key];
            value.as_i64().or_else(|| value.as_f64().map(|value| value as i64))
        };
        match (number("used"), number("total")) {
            (Some(used), Some(total)) => Ok(Quota { used, total }),
            _ => fail("Nextcloud returned no storage information."),
        }
    }

    pub async fn current_user(&self) -> Result<Value> {
        let data = self.read(self.ocs(Method::GET, &["cloud", "user"])?, &[200]).await?;
        let mut body: Value = serde_json::from_slice(&data)?;
        Ok(body["ocs"]["data"].take())
    }
}

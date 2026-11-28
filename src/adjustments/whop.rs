//! Whop sandbox transport for approved USD refunds. Current API pinned to 2026-11-25.
use serde::Deserialize;
use serde_json::{json, Number, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, time::Duration};

use super::{invalid, valid_id, Error, Observation, RefundIntent, RefundProvider, Result};

const SANDBOX: &str = "https://sandbox-api.whop.com/api/v1";
const VERSION: &str = "2026-11-25";

pub struct Whop {
    http: ureq::Agent,
    base: String,
    token: String,
    account: String,
    caller: String,
}

fn provider_error(e: impl std::fmt::Display) -> Error {
    Error::Provider(e.to_string())
}

#[derive(Deserialize)]
struct Money {
    amount: String,
    currency: String,
}

impl Money {
    fn cents(&self) -> Result<i64> {
        if self.currency != "usd" {
            return Err(invalid("expected USD from Whop"));
        }
        let s = self.amount.strip_prefix('-').unwrap_or(&self.amount);
        let (whole, fraction) = s.split_once('.').unwrap_or((s, ""));
        if whole.is_empty()
            || fraction.len() > 2
            || !whole
                .bytes()
                .chain(fraction.bytes())
                .all(|b| b.is_ascii_digit())
        {
            return Err(invalid("invalid decimal USD amount from Whop"));
        }
        let scaled = format!("{whole}{fraction:0<2}")
            .parse::<i64>()
            .map_err(|_| Error::Overflow)?;
        Ok(if self.amount.starts_with('-') {
            -scaled
        } else {
            scaled
        })
    }
}

#[derive(Deserialize)]
struct Payment {
    id: String,
    account_id: String,
    currency: String,
    total: Money,
    refundable: bool,
    paid_at: Option<String>,
    refunded_amount: Option<Money>,
    metadata: Option<Value>,
}

#[derive(Deserialize)]
struct Refund {
    id: String,
    account_id: String,
    payment_id: String,
    amount: Money,
    metadata: Option<Value>,
    status: String,
}
#[derive(Deserialize)]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}
#[derive(Deserialize)]
struct Page {
    data: Vec<Refund>,
    page_info: PageInfo,
}

impl Whop {
    pub fn sandbox(token: String, account: String) -> Result<Self> {
        if token.is_empty() || !account.starts_with("biz_") || !valid_id(&account) {
            return Err(invalid("sandbox API key and biz_ account required"));
        }
        let caller = format!("{:x}", Sha256::digest(token.as_bytes()));
        Ok(Self {
            http: ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(15))
                .redirects(0)
                .build(),
            base: SANDBOX.into(),
            token,
            account,
            caller,
        })
    }

    fn request(&self, method: &str, path: &str) -> ureq::Request {
        self.http
            .request(method, &format!("{}{path}", self.base))
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Api-Version-Date", VERSION)
    }
}

impl RefundProvider for Whop {
    fn caller(&self) -> &str {
        &self.caller
    }

    fn retry_window(&self) -> Duration {
        Duration::from_secs(23 * 3600)
    }

    fn observe(&self, intent: &RefundIntent) -> Result<Option<Observation>> {
        let mut cursor: Option<String> = None;
        let mut seen = HashSet::new();
        let mut found = None;
        loop {
            let mut req = self
                .request("GET", "/refunds")
                .query("payment_id", &intent.payment)
                .query("account_id", &self.account);
            if let Some(c) = &cursor {
                req = req.query("after", c);
            }
            let page: Page = req
                .call()
                .map_err(provider_error)?
                .into_json()
                .map_err(provider_error)?;
            for refund in page.data {
                if refund
                    .metadata
                    .as_ref()
                    .and_then(|m| m["billing_credit"].as_str())
                    != Some(intent.id.as_str())
                {
                    continue;
                }
                if found.is_some()
                    || refund.payment_id != intent.payment
                    || refund.account_id != self.account
                    || refund.amount.cents()?.unsigned_abs() != intent.amount_cents as u64
                    || !refund.id.starts_with("rf_")
                {
                    return Ok(Some(Observation::Review));
                }
                found = Some(match refund.status.as_str() {
                    "succeeded" => Observation::Confirmed(refund.id),
                    "pending" => Observation::Pending,
                    _ => Observation::Review,
                });
            }
            if !page.page_info.has_next_page {
                return Ok(found);
            }
            let next = page
                .page_info
                .end_cursor
                .ok_or_else(|| invalid("missing Whop page cursor"))?;
            if next.is_empty() || !seen.insert(next.clone()) {
                return Err(invalid("invalid Whop pagination"));
            }
            cursor = Some(next);
        }
    }

    fn submit(&self, intent: &RefundIntent) -> Result<()> {
        if !valid_id(&intent.payment)
            || !intent.payment.starts_with("pay_")
            || intent.amount_cents <= 0
        {
            return Err(invalid("invalid payment or refund amount"));
        }
        let path = format!("/payments/{}", intent.payment);
        let payment: Payment = self
            .request("GET", &path)
            .call()
            .map_err(provider_error)?
            .into_json()
            .map_err(provider_error)?;
        let refunded = payment
            .refunded_amount
            .as_ref()
            .map(Money::cents)
            .transpose()?
            .unwrap_or(0)
            .unsigned_abs();
        if payment.id != intent.payment
            || payment.account_id != self.account
            || payment.currency != "usd"
            || payment.total.cents()? != intent.issued_cents
            || payment.paid_at.is_none()
            || !payment.refundable
            || payment
                .metadata
                .as_ref()
                .and_then(|m| m["billing_invoice"].as_str())
                != Some(intent.invoice.as_str())
            || refunded + intent.amount_cents as u64 > intent.issued_cents as u64
        {
            return Err(invalid(
                "Whop payment does not match the collected invoice or refundable balance",
            ));
        }
        let amount: Number = format!(
            "{}.{:02}",
            intent.amount_cents / 100,
            intent.amount_cents % 100
        )
        .parse()?;
        let body = json!({"partial_amount":amount,"metadata":{"billing_credit":intent.id}});
        let response: Value = self
            .request("POST", &format!("{path}/refund"))
            .set("Idempotency-Key", &intent.id)
            .send_json(body)
            .map_err(provider_error)?
            .into_json()
            .map_err(provider_error)?;
        if response["id"].as_str() != Some(intent.payment.as_str()) {
            return Err(invalid("unexpected Whop acknowledgement"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use tiny_http::{Request, Response, Server};

    fn server() -> (Server, Whop, RefundIntent) {
        let server = Server::http("127.0.0.1:0").unwrap();
        let mut client = Whop::sandbox("sandbox_fixture".into(), "biz_test".into()).unwrap();
        client.base = format!("http://{}/api/v1", server.server_addr());
        let intent = RefundIntent {
            id: "credit:inv_1:2026-12-02".into(),
            invoice: "inv_1".into(),
            payment: "pay_1".into(),
            issued_cents: 10000,
            amount_cents: 1001,
        };
        (server, client, intent)
    }

    fn next(server: &Server) -> Request {
        let req = server
            .recv_timeout(Duration::from_secs(4))
            .unwrap()
            .expect("expected request");
        assert!(req.headers().iter().any(
            |h| h.field.equiv("Authorization") && h.value.as_str() == "Bearer sandbox_fixture"
        ));
        assert!(req
            .headers()
            .iter()
            .any(|h| h.field.equiv("Api-Version-Date") && h.value.as_str() == VERSION));
        req
    }
    fn respond(req: Request, body: Value) {
        req.respond(Response::from_string(body.to_string()))
            .unwrap();
    }

    #[test]
    fn sends_exact_partial_amount_and_reconciles_the_matching_refund_across_pages() {
        let (server, client, intent) = server();
        let handle = thread::spawn(move || {
            let get = next(&server);
            assert_eq!(get.url(), "/api/v1/payments/pay_1");
            respond(
                get,
                json!({"id":"pay_1","account_id":"biz_test","currency":"usd","total":{"amount":"100.00","currency":"usd"},"refundable":true,
                "paid_at":"2026-12-01T00:00:00Z","refunded_amount":null,"metadata":{"billing_invoice":"inv_1"}}),
            );
            let mut post = next(&server);
            assert_eq!(post.method().as_str(), "POST");
            assert_eq!(post.url(), "/api/v1/payments/pay_1/refund");
            assert!(post
                .headers()
                .iter()
                .any(|h| h.field.equiv("Idempotency-Key")
                    && h.value.as_str() == "credit:inv_1:2026-12-02"));
            let body: Value = serde_json::from_reader(post.as_reader()).unwrap();
            assert_eq!(body["partial_amount"].to_string(), "10.01");
            assert_eq!(
                body["metadata"]["billing_credit"],
                "credit:inv_1:2026-12-02"
            );
            respond(post, json!({"id":"pay_1"}));
            let first = next(&server);
            assert!(
                first.url().contains("account_id=biz_test")
                    && first.url().contains("payment_id=pay_1")
            );
            let mut refund = json!({"id":"rf_unrelated","payment_id":"pay_1","account_id":"biz_test",
                "amount":{"amount":"10.01","currency":"usd"},"status":"succeeded","metadata":{}});
            respond(
                first,
                json!({"data":[refund.clone()],"page_info":{"has_next_page":true,"end_cursor":"page2"}}),
            );
            let second = next(&server);
            assert!(second.url().contains("after=page2"));
            refund["id"] = json!("rf_match");
            refund["metadata"] = body["metadata"].clone();
            respond(
                second,
                json!({"data":[refund],"page_info":{"has_next_page":false,"end_cursor":null}}),
            );
        });
        client.submit(&intent).unwrap();
        assert_eq!(
            client.observe(&intent).unwrap(),
            Some(Observation::Confirmed("rf_match".into()))
        );
        handle.join().unwrap();
    }

    #[test]
    fn refuses_a_payment_for_another_invoice_before_writing() {
        let (server, client, intent) = server();
        let handle = thread::spawn(move || {
            let req = next(&server);
            respond(
                req,
                json!({"id":"pay_1","account_id":"biz_test","currency":"usd","total":{"amount":"100.00","currency":"usd"},"refundable":true,
                "paid_at":"2026-12-01T00:00:00Z","refunded_amount":null,"metadata":{"billing_invoice":"inv_other"}}),
            );
        });
        assert!(matches!(client.submit(&intent), Err(Error::Invalid(_))));
        handle.join().unwrap();
    }
}

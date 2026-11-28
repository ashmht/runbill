use runbill::adjustments::{Invoice, Preview};
use std::fmt::Write;

fn usd(cents: i64) -> String {
    let value = cents.unsigned_abs();
    let sign = if cents < 0 { "-" } else { "" };
    format!("{sign}${}.{:02}", value / 100, value % 100)
}

// All dynamic text comes from validated identifiers, dates or integers.
pub fn html(invoice: &Invoice, p: &Preview<'_>) -> String {
    let mut out = include_str!("review.html").to_owned();
    write!(
        out,
        "<p>Invoice review · {}</p><h1>{}</h1><p>{} through {} (exclusive) · {} · USD</p>",
        invoice.customer,
        invoice.id,
        invoice.period_start,
        invoice.period_end_exclusive,
        invoice.meter
    )
    .unwrap();
    let difference = if p.total_credit_cents >= 0 {
        "Cumulative credit"
    } else {
        "Additional amount due"
    };
    write!(out,"<div class=summary><div>Issued<strong>{}</strong></div><div>Revised<strong>{}</strong></div><div>{difference}<strong>{}</strong></div></div>",
        usd(p.issued_cents),usd(p.revised_cents),usd(p.total_credit_cents.abs())).unwrap();
    write!(out, "<h2>Usage and contract evidence</h2><p>Rates are USD per million units. Terms recorded through {}.</p><div class=scroll><table><thead><tr><th>Usage event</th><th>Units</th><th>Original rate</th><th>Revised rate</th></tr></thead><tbody>",p.as_of).unwrap();
    for e in &p.evidence {
        write!(out,"<tr><td>{}<small>{}</small></td><td>{}</td><td>{}<small>{}</small></td><td>{}<small>{} · effective {}</small></td></tr>",
            e.usage.id,e.usage.service_date,e.usage.units, usd_rate(e.original_rate.cents_per_million),e.original_rate.id,
            usd_rate(e.revised_rate.cents_per_million),e.revised_rate.id, e.revised_rate.effective_on).unwrap();
    }
    out.push_str("</tbody></table></div><footer>Approval deducts any credits already recorded for this invoice. The issued invoice is preserved.</footer></main></body></html>");
    out
}
fn usd_rate(cents: u64) -> String {
    format!("${}.{:02}", cents / 100, cents % 100)
}

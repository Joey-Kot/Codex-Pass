use super::QuotaSource;
use crate::account::{Credit, Credits};
use chrono::{DateTime, Local, Utc};
use futures_util::{StreamExt, stream};
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};
use tokio::time::Instant;
use uuid::Uuid;

const TICKET_TTL: Duration = Duration::from_secs(5 * 60);

pub(in crate::report::web) struct CreditInventory {
    pub count: usize,
    pub credits: Vec<ResetCredit>,
}

pub(in crate::report::web) struct ResetCredit {
    pub title: String,
    pub granted_at: Option<DateTime<Local>>,
    pub expires_at: Option<DateTime<Local>>,
    pub supported: bool,
    pub ticket: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::report::web) enum RedeemResult {
    Reset(Option<i64>),
    AlreadyRedeemed,
    NothingToReset,
    Unavailable,
    InvalidTicket,
    Uncertain,
    LookupFailed,
}

pub(super) type Offers = HashMap<(usize, String), Offer>;

pub(super) struct Offer {
    ticket: Uuid,
    issued: Instant,
    used: bool,
    // Preserve the upstream idempotency key across refreshed confirmations if the
    // previous response was lost. Two open tabs share the same one-shot ticket.
    request_id: Uuid,
}

impl Offer {
    fn new() -> Self {
        Self {
            ticket: Uuid::new_v4(),
            issued: Instant::now(),
            used: false,
            request_id: Uuid::new_v4(),
        }
    }

    fn renew(&mut self) {
        self.ticket = Uuid::new_v4();
        self.issued = Instant::now();
        self.used = false;
    }
}

struct Available {
    count: usize,
    credits: Vec<Credit>,
    identifiable: HashSet<String>,
}

impl From<Credits> for Available {
    fn from(reply: Credits) -> Self {
        let mut credits: Vec<_> = reply
            .credits
            .into_iter()
            .flatten()
            .filter(|c| c.status.as_deref() == Some("available"))
            .collect();
        credits.sort_by(|a, b| {
            a.granted_at
                .cmp(&b.granted_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut ids = HashMap::new();
        for id in credits
            .iter()
            .filter_map(|credit| credit.id.as_deref())
            .filter(|id| !id.trim().is_empty())
        {
            *ids.entry(id).or_insert(0_usize) += 1;
        }
        let identifiable = ids
            .into_iter()
            .filter(|(_, count)| *count == 1)
            .map(|(id, _)| id.to_owned())
            .collect();
        Self {
            count: reply.available_count,
            credits,
            identifiable,
        }
    }
}

fn eligible(credit: &Credit, now: DateTime<Utc>) -> bool {
    credit.is_supported_by_plan != Some(false)
        && credit.expires_at.is_none_or(|date| date > now)
        && credit.granted_at.is_none_or(|date| date <= now)
}

impl QuotaSource {
    pub(super) async fn inventories(&self) -> Vec<Option<CreditInventory>> {
        stream::iter(0..self.api.pool.len())
            .map(|index| self.inventory(index))
            .buffered(4)
            .collect()
            .await
    }

    async fn available(&self, index: usize) -> Option<Available> {
        self.api.credits(index).await.ok().map(Available::from)
    }

    async fn inventory(&self, index: usize) -> Option<CreditInventory> {
        let available = self.available(index).await?;
        let now = Utc::now();
        let mut offers = self.offers.lock().await;
        let complete = available.credits.len() == available.count
            && available.identifiable.len() == available.count;
        let mut credits = Vec::with_capacity(available.credits.len());
        for credit in available.credits {
            let mut ticket = None;
            if let Some(id) = &credit.id
                && available.count > 0
                && available.identifiable.contains(id)
                && eligible(&credit, now)
            {
                let offer = offers.entry((index, id.clone())).or_insert_with(Offer::new);
                if offer.issued.elapsed() >= TICKET_TTL {
                    offer.renew();
                }
                if !offer.used {
                    ticket = Some(offer.ticket.to_string());
                }
            }
            credits.push(ResetCredit {
                title: credit
                    .title
                    .filter(|s| !s.is_empty())
                    .or(credit.reset_type)
                    .unwrap_or_default(),
                granted_at: credit.granted_at.map(|date| date.with_timezone(&Local)),
                expires_at: credit.expires_at.map(|date| date.with_timezone(&Local)),
                supported: credit.is_supported_by_plan != Some(false),
                ticket,
            });
        }
        offers.retain(|(account, id), offer| {
            *account != index
                || available.identifiable.contains(id)
                || ((!complete || offer.used) && offer.issued.elapsed() < TICKET_TTL)
        });
        Some(CreditInventory {
            count: available.count,
            credits,
        })
    }

    pub(in crate::report::web) async fn redeem(&self, ticket: &str) -> RedeemResult {
        let Ok(ticket) = Uuid::parse_str(ticket) else {
            return RedeemResult::InvalidTicket;
        };
        let (key, request_id) = {
            let mut offers = self.offers.lock().await;
            let Some((key, offer)) = offers.iter_mut().find(|(_, offer)| offer.ticket == ticket)
            else {
                return RedeemResult::InvalidTicket;
            };
            if offer.used || offer.issued.elapsed() >= TICKET_TTL {
                return RedeemResult::InvalidTicket;
            }
            offer.used = true;
            offer.issued = Instant::now();
            (key.clone(), offer.request_id)
        };

        let result = self.redeem_available(key.0, &key.1, request_id).await;
        // Offer a fresh confirmation following a new GET, never automatically replay a POST.
        // An uncertain result must retain its original upstream idempotency key.
        if let Some(offer) = self.offers.lock().await.get_mut(&key)
            && offer.ticket == ticket
        {
            match result {
                RedeemResult::LookupFailed | RedeemResult::Uncertain => offer.renew(),
                RedeemResult::NothingToReset => *offer = Offer::new(),
                _ => {}
            }
        }
        result
    }

    async fn redeem_available(&self, index: usize, id: &str, request_id: Uuid) -> RedeemResult {
        let Some(available) = self.available(index).await else {
            return RedeemResult::LookupFailed;
        };
        if available.count == 0
            || !available.identifiable.contains(id)
            || !available
                .credits
                .iter()
                .any(|credit| credit.id.as_deref() == Some(id) && eligible(credit, Utc::now()))
        {
            return RedeemResult::Unavailable;
        }

        let reply = self.api.redeem_with_id(index, id, request_id).await;
        *self.cache.lock().await = None;
        match reply {
            Ok(result) => match result.code.as_deref() {
                Some("reset") => RedeemResult::Reset(result.windows_reset),
                Some("already_redeemed") => RedeemResult::AlreadyRedeemed,
                Some("nothing_to_reset") => RedeemResult::NothingToReset,
                Some("no_credit") => RedeemResult::Unavailable,
                _ => RedeemResult::Uncertain,
            },
            Err(_) => RedeemResult::Uncertain,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Available;
    use crate::account::Credits;
    use serde_json::json;

    #[test]
    fn only_unique_available_credit_ids_can_be_addressed() {
        let reply: Credits = serde_json::from_value(json!({
            "available_count": 9,
            "credits": [
                {"status":"available","id":"known"},
                {"status":"available","id":"duplicate"},
                {"status":"available","id":"duplicate"},
                {"status":"available","id":" "},
                {"status":"available"},
                {"status":"redeemed","id":"used"}
            ]
        }))
        .unwrap();
        let inventory = Available::from(reply);
        assert_eq!(inventory.count, 9);
        assert_eq!(inventory.credits.len(), 5);
        assert_eq!(
            inventory.identifiable.into_iter().collect::<Vec<_>>(),
            ["known"]
        );
    }
}

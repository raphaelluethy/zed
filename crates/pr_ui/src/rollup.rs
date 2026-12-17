use std::collections::BTreeMap;

use anyhow::Result;
use git::pull_requests::{RequestedReviewer, ReviewState};
use gpui::SharedString;

use crate::loader::Session;

impl Session {
    pub async fn reviewers(&self, number: u32) -> Result<SharedString> {
        let host = self.host()?;
        let remote = &self.target.remote;
        let token = Some(self.token.as_str());
        let client = self.client.as_ref();
        let mut states = BTreeMap::new();
        let mut cursor = None;
        for _ in 0..20 {
            let page = host
                .reviews(remote, number, cursor.as_ref(), token, client)
                .await?;
            for review in page.items {
                let Some(author) = review.author else {
                    continue;
                };
                match review.state {
                    ReviewState::Approved => {
                        states.insert(author, "✓");
                    }
                    ReviewState::ChangesRequested => {
                        states.insert(author, "Changes requested");
                    }
                    ReviewState::Dismissed => {
                        states.remove(&author);
                    }
                    ReviewState::Commented | ReviewState::Pending => {}
                }
            }
            cursor = page.next_page;
            if cursor.is_none() {
                break;
            }
        }
        anyhow::ensure!(cursor.is_none(), "Too many reviews");
        for _ in 0..20 {
            let page = host
                .requested_reviewers(remote, number, cursor.as_ref(), token, client)
                .await?;
            for reviewer in page.items {
                let login = match reviewer {
                    RequestedReviewer::User(login) => login,
                    RequestedReviewer::Team(slug) => format!("@{slug}").into(),
                };
                states.insert(login, "Pending");
            }
            cursor = page.next_page;
            if cursor.is_none() {
                break;
            }
        }
        anyhow::ensure!(cursor.is_none(), "Too many reviewers");
        if states.is_empty() {
            return Ok("No reviewers".into());
        }
        Ok(states
            .into_iter()
            .map(|(login, status)| format!("{login} {status}"))
            .collect::<Vec<_>>()
            .join(" · ")
            .into())
    }
}

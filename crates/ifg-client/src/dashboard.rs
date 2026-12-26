//! Cross-repository personal work items (`GET /users/me/work-items`).
//!
//! The server filters to repositories the caller may read, applies the section
//! predicate and stable ordering in SQL, and only then counts and pages. The
//! client sends the raw response unchanged so unknown server fields survive.

use serde_json::Value;

use crate::error::Error;
use crate::http::Client;

impl Client {
    /// One page of a cross-repository work section. `section` is one of
    /// `assigned_issues`, `requested_reviews`, `authored_pulls`, `failed_ci`,
    /// `pending_ci` or `unread_notifications`; `org` narrows to one namespace.
    pub async fn work_items_page(
        &self,
        section: &str,
        org: Option<&str>,
        page: u64,
        per_page: u64,
    ) -> Result<Value, Error> {
        self.work_items_filtered_page(section, org, &[], page, per_page)
            .await
    }

    /// A work section with a repository exclusion applied by the server.
    pub async fn work_items_filtered_page(
        &self,
        section: &str,
        org: Option<&str>,
        exclude: &[String],
        page: u64,
        per_page: u64,
    ) -> Result<Value, Error> {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.append_pair("section", section);
        if let Some(org) = org {
            query.append_pair("org", org);
        }
        if !exclude.is_empty() {
            query.append_pair("exclude", &exclude.join(","));
        }
        query.append_pair("page", &page.to_string());
        query.append_pair("per_page", &per_page.to_string());
        self.send(
            crate::Method::GET,
            &format!("users/me/work-items?{}", query.finish()),
            None,
        )
        .await
    }
}

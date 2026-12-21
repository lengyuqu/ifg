//! Repository boards (`/repos/{owner}/{name}/boards`) — Kanban boards, their
//! columns and cards. Positions are 0-based; the server keeps each column a
//! contiguous `0..n` ordering.
//!
//! Every typed request has a `*_raw` twin returning the server's JSON value for
//! `--json` output (D5), so unknown server fields survive unchanged.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Error;
use crate::http::Client;
use crate::repos::{repo_path, to_body};
use crate::Issue;

/// A board row (`GET …/boards`, create, update).
#[derive(Debug, Clone, Deserialize)]
pub struct Board {
    pub id: i64,
    #[serde(default)]
    pub repo_id: Option<i64>,
    #[serde(default)]
    pub org_id: Option<i64>,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub created_by: i64,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

/// A board column.
#[derive(Debug, Clone, Deserialize)]
pub struct BoardColumn {
    pub id: i64,
    pub board_id: i64,
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
    pub position: i32,
    #[serde(default)]
    pub created_at: Option<String>,
}

/// A board card. `issue_id` is the issue database id, not its repository
/// number; resolve a number through `GET …/issues/{number}` first.
#[derive(Debug, Clone, Deserialize)]
pub struct BoardCard {
    pub id: i64,
    pub column_id: i64,
    #[serde(default)]
    pub issue_id: Option<i64>,
    #[serde(default)]
    pub note: Option<String>,
    pub position: i32,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

/// A card inside a board view: the card fields flattened, plus the enriched
/// issue (`null` for a note-only card).
#[derive(Debug, Clone, Deserialize)]
pub struct BoardCardFull {
    #[serde(flatten)]
    pub card: BoardCard,
    #[serde(default)]
    pub issue: Option<Issue>,
}

/// A column with its cards in order.
#[derive(Debug, Clone, Deserialize)]
pub struct BoardColumnFull {
    pub column: BoardColumn,
    pub cards: Vec<BoardCardFull>,
}

/// `GET …/boards/{id}`: the board with columns, cards and linked issues.
#[derive(Debug, Clone, Deserialize)]
pub struct BoardFull {
    pub board: Board,
    pub columns: Vec<BoardColumnFull>,
}

/// `PATCH …/boards/{id}` body; omitted fields stay unchanged.
#[derive(Debug, Default, Serialize)]
pub struct UpdateBoardOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// `PATCH …/boards/{id}/columns/{col_id}` body; omitted fields stay unchanged.
#[derive(Debug, Default, Serialize)]
pub struct UpdateColumnOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

/// `PATCH …/boards/{id}/cards/{card_id}` body.
///
/// `issue_id` is tri-state: `None` omits the field (keep the current link),
/// `Some(None)` serializes JSON `null` (unlink), `Some(Some(id))` links that
/// issue of the same repository.
#[derive(Debug, Default, Serialize)]
pub struct UpdateCardOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue_id: Option<Option<i64>>,
}

#[derive(Serialize)]
struct CreateBoardBody<'a> {
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
}

#[derive(Serialize)]
struct CreateColumnBody<'a> {
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    color: Option<&'a str>,
}

#[derive(Serialize)]
struct CreateCardBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    issue_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<&'a str>,
}

#[derive(Serialize)]
struct MoveCardBody {
    column_id: i64,
    position: i32,
}

#[derive(Serialize)]
struct ReorderCardsBody {
    positions: Vec<(i64, i32)>,
}

/// Accessor for the board endpoints of one repository.
pub struct Boards<'a> {
    client: &'a Client,
    owner: String,
    repo: String,
}

impl Client {
    /// Board endpoints of `owner/repo`.
    pub fn boards(&self, owner: &str, repo: &str) -> Boards<'_> {
        Boards {
            client: self,
            owner: owner.to_string(),
            repo: repo.to_string(),
        }
    }
}

impl Boards<'_> {
    fn base(&self) -> String {
        format!("{}/boards", repo_path(&self.owner, &self.repo))
    }

    fn board_path(&self, board_id: i64) -> String {
        format!("{}/{board_id}", self.base())
    }

    fn column_path(&self, board_id: i64, column_id: i64) -> String {
        format!("{}/columns/{column_id}", self.board_path(board_id))
    }

    fn card_path(&self, board_id: i64, card_id: i64) -> String {
        format!("{}/cards/{card_id}", self.board_path(board_id))
    }

    /// `GET …/boards`.
    pub async fn list_raw(&self) -> Result<Value, Error> {
        self.client
            .send(crate::Method::GET, &self.base(), None)
            .await
    }

    /// Typed twin of [`Boards::list_raw`].
    pub async fn list(&self) -> Result<Vec<Board>, Error> {
        self.client
            .send(crate::Method::GET, &self.base(), None)
            .await
    }

    /// `GET …/boards/{id}`.
    pub async fn get_raw(&self, board_id: i64) -> Result<Value, Error> {
        self.client
            .send(crate::Method::GET, &self.board_path(board_id), None)
            .await
    }

    /// Typed twin of [`Boards::get_raw`].
    pub async fn get(&self, board_id: i64) -> Result<BoardFull, Error> {
        self.client
            .send(crate::Method::GET, &self.board_path(board_id), None)
            .await
    }

    /// `POST …/boards`.
    pub async fn create_raw(&self, name: &str, description: Option<&str>) -> Result<Value, Error> {
        let body = to_body(&CreateBoardBody { name, description })?;
        self.client
            .send(crate::Method::POST, &self.base(), Some(&body))
            .await
    }

    /// Typed twin of [`Boards::create_raw`].
    pub async fn create(&self, name: &str, description: Option<&str>) -> Result<Board, Error> {
        let body = to_body(&CreateBoardBody { name, description })?;
        self.client
            .send(crate::Method::POST, &self.base(), Some(&body))
            .await
    }

    /// `PATCH …/boards/{id}`.
    pub async fn update_raw(
        &self,
        board_id: i64,
        options: &UpdateBoardOptions,
    ) -> Result<Value, Error> {
        let body = to_body(options)?;
        self.client
            .send(
                crate::Method::PATCH,
                &self.board_path(board_id),
                Some(&body),
            )
            .await
    }

    /// `DELETE …/boards/{id}`; 204 becomes `null`.
    pub async fn delete_raw(&self, board_id: i64) -> Result<Value, Error> {
        let bytes = self
            .client
            .raw(crate::Method::DELETE, &self.board_path(board_id), None)
            .await?;
        crate::error::json_or_null(&bytes)
    }

    /// `POST …/boards/{id}/columns`.
    pub async fn create_column_raw(
        &self,
        board_id: i64,
        name: &str,
        color: Option<&str>,
    ) -> Result<Value, Error> {
        let body = to_body(&CreateColumnBody { name, color })?;
        let path = format!("{}/columns", self.board_path(board_id));
        self.client
            .send(crate::Method::POST, &path, Some(&body))
            .await
    }

    /// Typed twin of [`Boards::create_column_raw`].
    pub async fn create_column(
        &self,
        board_id: i64,
        name: &str,
        color: Option<&str>,
    ) -> Result<BoardColumn, Error> {
        let body = to_body(&CreateColumnBody { name, color })?;
        let path = format!("{}/columns", self.board_path(board_id));
        self.client
            .send(crate::Method::POST, &path, Some(&body))
            .await
    }

    /// `PATCH …/boards/{id}/columns/{col_id}`.
    pub async fn update_column_raw(
        &self,
        board_id: i64,
        column_id: i64,
        options: &UpdateColumnOptions,
    ) -> Result<Value, Error> {
        let body = to_body(options)?;
        self.client
            .send(
                crate::Method::PATCH,
                &self.column_path(board_id, column_id),
                Some(&body),
            )
            .await
    }

    /// `DELETE …/boards/{id}/columns/{col_id}`; 204 becomes `null`.
    pub async fn delete_column_raw(&self, board_id: i64, column_id: i64) -> Result<Value, Error> {
        let bytes = self
            .client
            .raw(
                crate::Method::DELETE,
                &self.column_path(board_id, column_id),
                None,
            )
            .await?;
        crate::error::json_or_null(&bytes)
    }

    /// `POST …/boards/{id}/columns/{col_id}/cards`.
    pub async fn create_card_raw(
        &self,
        board_id: i64,
        column_id: i64,
        issue_id: Option<i64>,
        note: Option<&str>,
    ) -> Result<Value, Error> {
        let body = to_body(&CreateCardBody { issue_id, note })?;
        let path = format!("{}/cards", self.column_path(board_id, column_id));
        self.client
            .send(crate::Method::POST, &path, Some(&body))
            .await
    }

    /// `PATCH …/boards/{id}/cards/{card_id}`.
    pub async fn update_card_raw(
        &self,
        board_id: i64,
        card_id: i64,
        options: &UpdateCardOptions,
    ) -> Result<Value, Error> {
        let body = to_body(options)?;
        self.client
            .send(
                crate::Method::PATCH,
                &self.card_path(board_id, card_id),
                Some(&body),
            )
            .await
    }

    /// `POST …/boards/{id}/cards/{card_id}/move`.
    pub async fn move_card_raw(
        &self,
        board_id: i64,
        card_id: i64,
        column_id: i64,
        position: i32,
    ) -> Result<Value, Error> {
        let body = to_body(&MoveCardBody {
            column_id,
            position,
        })?;
        let path = format!("{}/move", self.card_path(board_id, card_id));
        self.client
            .send(crate::Method::POST, &path, Some(&body))
            .await
    }

    /// `POST …/boards/{id}/cards/reorder`.
    pub async fn reorder_cards_raw(
        &self,
        board_id: i64,
        positions: &[(i64, i32)],
    ) -> Result<Value, Error> {
        let body = to_body(&ReorderCardsBody {
            positions: positions.to_vec(),
        })?;
        let path = format!("{}/cards/reorder", self.board_path(board_id));
        self.client
            .send(crate::Method::POST, &path, Some(&body))
            .await
    }

    /// `DELETE …/boards/{id}/cards/{card_id}`; 204 becomes `null`.
    pub async fn delete_card_raw(&self, board_id: i64, card_id: i64) -> Result<Value, Error> {
        let bytes = self
            .client
            .raw(
                crate::Method::DELETE,
                &self.card_path(board_id, card_id),
                None,
            )
            .await?;
        crate::error::json_or_null(&bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_card_options_keep_omitted_null_and_value_distinct() {
        let omitted = serde_json::to_value(UpdateCardOptions::default()).unwrap();
        assert_eq!(omitted, serde_json::json!({}));

        let cleared = UpdateCardOptions {
            note: None,
            issue_id: Some(None),
        };
        assert_eq!(
            serde_json::to_value(cleared).unwrap(),
            serde_json::json!({"issue_id": null})
        );

        let linked = UpdateCardOptions {
            note: Some("kept".into()),
            issue_id: Some(Some(42)),
        };
        assert_eq!(
            serde_json::to_value(linked).unwrap(),
            serde_json::json!({"note": "kept", "issue_id": 42})
        );
    }
}

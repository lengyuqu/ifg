//! `ifg board …` and its `ifg project …` alias: repository-scoped Kanban
//! boards, their columns and cards.
//!
//! All board/column/card selectors accept a numeric id or an exact name
//! (note text for cards). Ambiguous names are refused with the candidate ids;
//! write commands never guess a target. Positions are 0-based and match the
//! server/web board ordering.
//!
//! Structured output (`--json` / `--template`) keeps the server documents for
//! list/view/create/edit/move/reorder; delete operations return a small
//! client-built object (`deleted`, `id`, and deletion counts). Impact warnings
//! go to stderr so stdout remains one JSON value.

use ifg_client::{
    Board, BoardCard, BoardCardFull, BoardColumn, BoardColumnFull, BoardFull, UpdateBoardOptions,
    UpdateCardOptions, UpdateColumnOptions,
};
use serde_json::{json, Value};

use super::{bootstrap, confirm, show};
use crate::cli::{BoardCardCommand, BoardColumnCommand, BoardCommand, BoardSelector, Cli};
use crate::context::{resolve_repo, RepoContext};
use crate::error::AppError;
use crate::output;

#[derive(Clone, Copy)]
struct BoardSelection {
    by: Option<BoardSelector>,
    legacy_alias: bool,
    write: bool,
}

pub async fn run(
    command: &BoardCommand,
    cli: &Cli,
    by: Option<BoardSelector>,
    legacy_alias: bool,
) -> Result<(), AppError> {
    validate(command)?;
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let structured = cli.structured();
    let selection = BoardSelection {
        by,
        legacy_alias,
        write: !matches!(
            command,
            BoardCommand::List
                | BoardCommand::View { .. }
                | BoardCommand::Column {
                    command: BoardColumnCommand::List { .. }
                }
                | BoardCommand::Card {
                    command: BoardCardCommand::List { .. }
                }
        ),
    };
    let boards = ctx.client.boards(&repo.owner, &repo.name);
    match command {
        BoardCommand::List => {
            if structured {
                let raw = boards.list_raw().await?;
                show(cli, &raw);
                return Ok(());
            }
            let items = boards.list().await?;
            if items.is_empty() {
                output::line!("No boards in {repo}.");
                return Ok(());
            }
            let rows: Vec<Vec<String>> = items
                .iter()
                .map(|board| {
                    vec![
                        board.id.to_string(),
                        clean(&board.name, 80),
                        clean_option(board.description.as_deref(), 80),
                    ]
                })
                .collect();
            output::print_table(&["ID", "NAME", "DESCRIPTION"], &rows);
            Ok(())
        }
        BoardCommand::View { board } => {
            let (_, raw, full) = load_board(&ctx, &repo, board, selection).await?;
            if structured {
                show(cli, &raw);
                return Ok(());
            }
            print_board(&repo, &full);
            Ok(())
        }
        BoardCommand::Create { name, description } => {
            if legacy_alias {
                eprintln!(
                    "ifg project creates repository board '{}' in {repo}; use ifg projects for cross-repository projects.",
                    clean(name, 80)
                );
            }
            let value = boards.create_raw(name, description.as_deref()).await?;
            if structured {
                show(cli, &value);
                return Ok(());
            }
            let created = parse::<Board>(value)?;
            output::line!(
                "Created {} with 3 default columns.",
                identity(&repo, &created)
            );
            Ok(())
        }
        BoardCommand::Edit {
            board,
            name,
            description,
        } => {
            let existing = find_board(&ctx, &repo, board, selection).await?;
            let options = UpdateBoardOptions {
                name: name.clone(),
                description: description.clone(),
            };
            let value = boards.update_raw(existing.id, &options).await?;
            if structured {
                show(cli, &value);
                return Ok(());
            }
            let updated = parse::<Board>(value)?;
            output::line!("Updated {}.", identity(&repo, &updated));
            Ok(())
        }
        BoardCommand::Delete { board, yes } => {
            let (board, _, full) = load_board(&ctx, &repo, board, selection).await?;
            let cards: Vec<String> = full
                .columns
                .iter()
                .flat_map(|column| {
                    column
                        .cards
                        .iter()
                        .map(move |card| card_summary(&column.column, card))
                })
                .collect();
            let columns_count = full.columns.len();
            let cards_count = cards.len();
            warn_impact(&format!(
                "deleting {} also deletes {} column(s) and {} card(s):",
                identity(&repo, &board),
                columns_count,
                cards_count
            ));
            for card in &cards {
                eprintln!("  - {card}");
            }
            if !yes
                && !confirm(&format!(
                    "Delete {} with {} column(s) and {} card(s)?",
                    identity(&repo, &board),
                    columns_count,
                    cards_count
                ))?
            {
                return aborted(cli, structured);
            }
            boards.delete_raw(board.id).await?;
            let result = json!({
                "deleted": true,
                "id": board.id,
                "columns_deleted": columns_count,
                "cards_deleted": cards_count,
            });
            if structured {
                show(cli, &result);
            } else {
                output::line!(
                    "Deleted board '{}' (#{}) ({} card(s) removed).",
                    clean(&board.name, 80),
                    board.id,
                    cards_count
                );
            }
            Ok(())
        }
        BoardCommand::Column { command } => run_column(&ctx, &repo, cli, command, selection).await,
        BoardCommand::Card { command } => run_card(&ctx, &repo, cli, command, selection).await,
    }
}

fn validate(command: &BoardCommand) -> Result<(), AppError> {
    match command {
        BoardCommand::Edit {
            name, description, ..
        } if name.is_none() && description.is_none() => {
            Err(AppError::Usage("specify --name or --description".into()))
        }
        BoardCommand::Column {
            command: BoardColumnCommand::Edit { name, color, .. },
        } if name.is_none() && color.is_none() => {
            Err(AppError::Usage("specify --name or --color".into()))
        }
        BoardCommand::Card {
            command: BoardCardCommand::Add { note, issue, .. },
        } if note.is_none() && issue.is_none() => {
            Err(AppError::Usage("specify --note or --issue".into()))
        }
        BoardCommand::Card {
            command:
                BoardCardCommand::Edit {
                    note,
                    issue,
                    clear_issue,
                    ..
                },
        } if note.is_none() && issue.is_none() && !clear_issue => Err(AppError::Usage(
            "specify --note, --issue or --clear-issue".into(),
        )),
        _ => Ok(()),
    }
}

async fn run_column(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    cli: &Cli,
    command: &BoardColumnCommand,
    selection: BoardSelection,
) -> Result<(), AppError> {
    let structured = cli.structured();
    let boards = ctx.client.boards(&repo.owner, &repo.name);
    match command {
        BoardColumnCommand::List { board } => {
            let (_, raw, full) = load_board(ctx, repo, board, selection).await?;
            if structured {
                let columns = raw.get("columns").cloned().unwrap_or_else(|| json!([]));
                show(cli, &columns);
                return Ok(());
            }
            if full.columns.is_empty() {
                output::line!(
                    "Board '{}' (#{}) has no columns.",
                    clean(&full.board.name, 80),
                    full.board.id
                );
                return Ok(());
            }
            let rows: Vec<Vec<String>> = full
                .columns
                .iter()
                .map(|column| {
                    vec![
                        column.column.id.to_string(),
                        column.column.position.to_string(),
                        column.cards.len().to_string(),
                        clean(&column.column.name, 80),
                        clean_option(column.column.color.as_deref(), 20),
                    ]
                })
                .collect();
            output::print_table(&["ID", "POS", "CARDS", "NAME", "COLOR"], &rows);
            Ok(())
        }
        BoardColumnCommand::Create { board, name, color } => {
            let board = find_board(ctx, repo, board, selection).await?;
            let value = boards
                .create_column_raw(board.id, name, color.as_deref())
                .await?;
            if structured {
                show(cli, &value);
                return Ok(());
            }
            let column = parse::<BoardColumn>(value)?;
            output::line!(
                "Created column '{}' (#{}) at position {} on board '{}' (#{}).",
                clean(&column.name, 80),
                column.id,
                column.position,
                clean(&board.name, 80),
                board.id
            );
            Ok(())
        }
        BoardColumnCommand::Edit {
            board,
            column,
            name,
            color,
        } => {
            let (_, _, full) = load_board(ctx, repo, board, selection).await?;
            let existing = resolve_column(&full, column)?;
            let options = UpdateColumnOptions {
                name: name.clone(),
                color: color.clone(),
            };
            let value = boards
                .update_column_raw(full.board.id, existing.id, &options)
                .await?;
            if structured {
                show(cli, &value);
                return Ok(());
            }
            let updated = parse::<BoardColumn>(value)?;
            output::line!(
                "Updated column '{}' (#{}).",
                clean(&updated.name, 80),
                updated.id
            );
            Ok(())
        }
        BoardColumnCommand::Delete { board, column, yes } => {
            let (_, _, full) = load_board(ctx, repo, board, selection).await?;
            let existing = resolve_column(&full, column)?;
            let column_full = full
                .columns
                .iter()
                .find(|entry| entry.column.id == existing.id)
                .ok_or_else(|| AppError::NotFound(format!("column #{} not found", existing.id)))?;
            let cards: Vec<String> = column_full
                .cards
                .iter()
                .map(|card| card_summary(&existing, card))
                .collect();
            let cards_count = cards.len();
            warn_impact(&format!(
                "deleting column '{}' (#{}) from board '{}' (#{}) deletes {} card(s):",
                clean(&existing.name, 80),
                existing.id,
                clean(&full.board.name, 80),
                full.board.id,
                cards_count
            ));
            for card in &cards {
                eprintln!("  - {card}");
            }
            if !yes
                && !confirm(&format!(
                    "Delete column '{}' (#{}) and its {} card(s) from {}?",
                    clean(&existing.name, 80),
                    existing.id,
                    cards_count,
                    identity(repo, &full.board)
                ))?
            {
                return aborted(cli, structured);
            }
            boards.delete_column_raw(full.board.id, existing.id).await?;
            let result = json!({
                "deleted": true,
                "id": existing.id,
                "cards_deleted": cards_count,
            });
            if structured {
                show(cli, &result);
            } else {
                output::line!(
                    "Deleted column '{}' (#{}) ({} card(s) removed).",
                    clean(&existing.name, 80),
                    existing.id,
                    cards_count
                );
            }
            Ok(())
        }
    }
}

async fn run_card(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    cli: &Cli,
    command: &BoardCardCommand,
    selection: BoardSelection,
) -> Result<(), AppError> {
    let structured = cli.structured();
    let boards = ctx.client.boards(&repo.owner, &repo.name);
    match command {
        BoardCardCommand::List { board, column } => {
            let (_, raw, full) = load_board(ctx, repo, board, selection).await?;
            if structured {
                let raw_columns = raw
                    .get("columns")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let cards: Vec<Value> = match column {
                    Some(selector) => {
                        let existing = resolve_column(&full, selector)?;
                        raw_columns
                            .iter()
                            .find(|entry| entry["column"]["id"].as_i64() == Some(existing.id))
                            .and_then(|entry| entry.get("cards").and_then(Value::as_array))
                            .cloned()
                            .unwrap_or_default()
                    }
                    None => raw_columns
                        .iter()
                        .flat_map(|entry| {
                            entry
                                .get("cards")
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default()
                        })
                        .collect(),
                };
                show(cli, &Value::Array(cards));
                return Ok(());
            }
            let entries: Vec<(&BoardColumn, &BoardCardFull)> = match column {
                Some(selector) => {
                    let existing = resolve_column(&full, selector)?;
                    full.columns
                        .iter()
                        .find(|entry| entry.column.id == existing.id)
                        .map(|entry| {
                            entry
                                .cards
                                .iter()
                                .map(|card| (&entry.column, card))
                                .collect()
                        })
                        .unwrap_or_default()
                }
                None => full
                    .columns
                    .iter()
                    .flat_map(|entry| entry.cards.iter().map(|card| (&entry.column, card)))
                    .collect(),
            };
            if entries.is_empty() {
                output::line!(
                    "No cards on board '{}' (#{}).",
                    clean(&full.board.name, 80),
                    full.board.id
                );
                return Ok(());
            }
            let rows: Vec<Vec<String>> = entries
                .iter()
                .map(|(column, card)| {
                    let issue = match &card.issue {
                        Some(issue) => format!("#{}", issue.number),
                        None => card
                            .card
                            .issue_id
                            .map(|id| format!("id:{id}"))
                            .unwrap_or_else(|| "—".into()),
                    };
                    vec![
                        card.card.id.to_string(),
                        format!("{} (#{})", clean(&column.name, 40), column.id),
                        card.card.position.to_string(),
                        issue,
                        clean_option(card.card.note.as_deref(), 120),
                    ]
                })
                .collect();
            output::print_table(&["ID", "COLUMN", "POS", "ISSUE", "NOTE"], &rows);
            Ok(())
        }
        BoardCardCommand::Add {
            board,
            column,
            note,
            issue,
        } => {
            let (_, _, full) = load_board(ctx, repo, board, selection).await?;
            let target = resolve_column(&full, column)?;
            let issue_id = match issue {
                Some(number) => Some(resolve_issue_id(ctx, repo, *number).await?),
                None => None,
            };
            let value = boards
                .create_card_raw(full.board.id, target.id, issue_id, note.as_deref())
                .await?;
            if structured {
                show(cli, &value);
                return Ok(());
            }
            let card = parse::<BoardCard>(value)?;
            output::line!(
                "Added card #{} to column '{}' (#{}) at position {}.",
                card.id,
                clean(&target.name, 80),
                target.id,
                card.position
            );
            Ok(())
        }
        BoardCardCommand::Edit {
            board,
            card,
            note,
            issue,
            clear_issue,
        } => {
            let (_, _, full) = load_board(ctx, repo, board, selection).await?;
            let location = resolve_card(&full, card)?;
            let issue_id = if let Some(number) = issue {
                Some(Some(resolve_issue_id(ctx, repo, *number).await?))
            } else if *clear_issue {
                Some(None)
            } else {
                None
            };
            let options = UpdateCardOptions {
                note: note.clone(),
                issue_id,
            };
            let value = boards
                .update_card_raw(full.board.id, location.card.card.id, &options)
                .await?;
            if structured {
                show(cli, &value);
                return Ok(());
            }
            let updated = parse::<BoardCard>(value)?;
            match updated.issue_id {
                Some(issue_id) => {
                    output::line!("Updated card #{} (issue id {}).", updated.id, issue_id)
                }
                None => output::line!("Updated card #{} (no linked issue).", updated.id),
            }
            Ok(())
        }
        BoardCardCommand::Move {
            board,
            card,
            column,
            position,
        } => {
            let (_, _, full) = load_board(ctx, repo, board, selection).await?;
            let location = resolve_card(&full, card)?;
            let target = resolve_column(&full, column)?;
            let target_entry = full
                .columns
                .iter()
                .find(|entry| entry.column.id == target.id)
                .ok_or_else(|| AppError::NotFound(format!("column #{} not found", target.id)))?;
            let position = match position {
                Some(position) => *position,
                None => {
                    let others = target_entry
                        .cards
                        .iter()
                        .filter(|entry| entry.card.id != location.card.card.id)
                        .count();
                    i32::try_from(others)
                        .map_err(|_| AppError::Other("column has too many cards".into()))?
                }
            };
            let value = boards
                .move_card_raw(full.board.id, location.card.card.id, target.id, position)
                .await?;
            if structured {
                show(cli, &value);
                return Ok(());
            }
            let moved = parse::<BoardCard>(value)?;
            output::line!(
                "Moved card #{} to column '{}' (#{}) at position {}.",
                moved.id,
                clean(&target.name, 80),
                target.id,
                moved.position
            );
            Ok(())
        }
        BoardCardCommand::Reorder {
            board,
            column,
            cards,
        } => {
            let (_, _, full) = load_board(ctx, repo, board, selection).await?;
            let target = resolve_column(&full, column)?;
            let entry = full
                .columns
                .iter()
                .find(|entry| entry.column.id == target.id)
                .ok_or_else(|| AppError::NotFound(format!("column #{} not found", target.id)))?;
            let mut ordered = Vec::with_capacity(cards.len());
            for selector in cards {
                let card = resolve_card_in_column(entry, selector)?;
                if ordered.contains(&card.id) {
                    return Err(AppError::Usage(format!(
                        "card #{} ({}) is listed more than once",
                        card.id,
                        clean(selector, 60)
                    )));
                }
                ordered.push(card.id);
            }
            let existing: Vec<i64> = entry.cards.iter().map(|card| card.card.id).collect();
            let missing: Vec<String> = existing
                .iter()
                .filter(|id| !ordered.contains(id))
                .map(|id| format!("#{id}"))
                .collect();
            if !missing.is_empty() {
                return Err(AppError::Usage(format!(
                    "list every card of column '{}' (#{}) exactly once; missing: {}",
                    clean(&target.name, 80),
                    target.id,
                    missing.join(", ")
                )));
            }
            let positions: Vec<(i64, i32)> = ordered
                .iter()
                .enumerate()
                .map(|(index, card_id)| {
                    let position = i32::try_from(index)
                        .map_err(|_| AppError::Other("column has too many cards".into()))?;
                    Ok((*card_id, position))
                })
                .collect::<Result<_, AppError>>()?;
            let value = boards.reorder_cards_raw(full.board.id, &positions).await?;
            if structured {
                show(cli, &value);
                return Ok(());
            }
            let order: Vec<String> = ordered.iter().map(|id| format!("#{id}")).collect();
            output::line!(
                "Reordered {} card(s) in column '{}' (#{}): {}.",
                ordered.len(),
                clean(&target.name, 80),
                target.id,
                order.join(", ")
            );
            Ok(())
        }
        BoardCardCommand::Delete { board, card, yes } => {
            let (_, _, full) = load_board(ctx, repo, board, selection).await?;
            let location = resolve_card(&full, card)?;
            let summary = card_summary(&location.column, &location.card);
            if !yes
                && !confirm(&format!(
                    "Delete {summary} from {}?",
                    identity(repo, &full.board)
                ))?
            {
                return aborted(cli, structured);
            }
            boards
                .delete_card_raw(full.board.id, location.card.card.id)
                .await?;
            let result = json!({"deleted": true, "id": location.card.card.id});
            if structured {
                show(cli, &result);
            } else {
                output::line!("Deleted card #{}.", location.card.card.id);
            }
            Ok(())
        }
    }
}

fn aborted(cli: &Cli, structured: bool) -> Result<(), AppError> {
    if structured {
        show(cli, &json!({"deleted": false}));
    } else {
        output::line!("Aborted.");
    }
    Ok(())
}

async fn find_board(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    selector: &str,
    selection: BoardSelection,
) -> Result<Board, AppError> {
    let boards = ctx.client.boards(&repo.owner, &repo.name).list().await?;
    let board = select_board(&boards, repo, selector, selection)?;
    if selection.legacy_alias && selection.write {
        eprintln!(
            "ifg project targets {}; use ifg projects for cross-repository projects.",
            identity(repo, board)
        );
    }
    Ok(board.clone())
}

fn identity(repo: &RepoContext, board: &Board) -> String {
    format!(
        "repository board '{}' (#{}) in {repo}",
        clean(&board.name, 80),
        board.id
    )
}

fn select_board<'a>(
    boards: &'a [Board],
    repo: &RepoContext,
    selector: &str,
    selection: BoardSelection,
) -> Result<&'a Board, AppError> {
    use std::io::IsTerminal;

    let numeric = selector.parse::<i64>().ok().filter(|id| *id > 0);
    if selection.by == Some(BoardSelector::Id) && numeric.is_none() {
        return Err(AppError::Usage(
            "--board-by id requires a positive board ID".into(),
        ));
    }
    if let Some(id) = numeric.filter(|_| selection.by != Some(BoardSelector::Name)) {
        let board = boards.iter().find(|board| board.id == id).ok_or_else(|| {
            AppError::NotFound(format!(
                "repository board #{id} not found in {repo}; run `ifg board list`"
            ))
        })?;
        if selection.by.is_none()
            && selection.write
            && !crate::input::enabled()
            && std::io::stdin().is_terminal()
        {
            if let Some(other) = boards
                .iter()
                .find(|other| other.name == selector && other.id != id)
            {
                return Err(AppError::Usage(format!(
                    "'{}' selects {} by ID and also matches {} by name; pass --board-by id or --board-by name",
                    clean(selector, 80), identity(repo, board), identity(repo, other)
                )));
            }
        }
        return Ok(board);
    }
    let matches: Vec<&Board> = boards
        .iter()
        .filter(|board| board.name == selector)
        .collect();
    match matches.as_slice() {
        [board] => Ok(*board),
        [] => Err(AppError::NotFound(format!(
            "no repository board '{}' in {repo}; run `ifg board list`",
            clean(selector, 80)
        ))),
        many => {
            let candidates: Vec<String> = many
                .iter()
                .map(|board| format!("#{} '{}'", board.id, clean(&board.name, 80)))
                .collect();
            Err(AppError::Usage(format!(
                "repository board name '{}' is ambiguous in {repo}: candidates {}; pass --board-by id and a numeric id",
                clean(selector, 80),
                candidates.join(", ")
            )))
        }
    }
}

async fn load_board(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    selector: &str,
    selection: BoardSelection,
) -> Result<(Board, Value, BoardFull), AppError> {
    let board = find_board(ctx, repo, selector, selection).await?;
    let raw = ctx
        .client
        .boards(&repo.owner, &repo.name)
        .get_raw(board.id)
        .await?;
    let full: BoardFull = serde_json::from_value(raw.clone())
        .map_err(|error| AppError::Other(format!("unexpected board response: {error}")))?;
    Ok((board, raw, full))
}

fn resolve_column(full: &BoardFull, selector: &str) -> Result<BoardColumn, AppError> {
    if let Ok(id) = selector.parse::<i64>() {
        if id > 0 {
            if let Some(column) = full.columns.iter().find(|entry| entry.column.id == id) {
                return Ok(column.column.clone());
            }
            return Err(AppError::NotFound(format!(
                "column #{id} not found on board '{}' (#{})",
                clean(&full.board.name, 80),
                full.board.id
            )));
        }
    }
    let matches: Vec<&BoardColumnFull> = full
        .columns
        .iter()
        .filter(|entry| entry.column.name == selector)
        .collect();
    match matches.as_slice() {
        [entry] => Ok(entry.column.clone()),
        [] => Err(AppError::NotFound(format!(
            "no column '{}' on board '{}' (#{}); run `ifg board column list`",
            clean(selector, 80),
            clean(&full.board.name, 80),
            full.board.id
        ))),
        many => {
            let candidates: Vec<String> = many
                .iter()
                .map(|entry| format!("#{} '{}'", entry.column.id, clean(&entry.column.name, 80)))
                .collect();
            Err(AppError::Usage(format!(
                "column name '{}' is ambiguous on board '{}' (#{}): candidates {}; pass the numeric id",
                clean(selector, 80),
                clean(&full.board.name, 80),
                full.board.id,
                candidates.join(", ")
            )))
        }
    }
}

struct CardLocation {
    column: BoardColumn,
    card: BoardCardFull,
}

fn resolve_card(full: &BoardFull, selector: &str) -> Result<CardLocation, AppError> {
    if let Ok(id) = selector.parse::<i64>() {
        if id > 0 {
            for entry in &full.columns {
                if let Some(card) = entry.cards.iter().find(|card| card.card.id == id) {
                    return Ok(CardLocation {
                        column: entry.column.clone(),
                        card: card.clone(),
                    });
                }
            }
            return Err(AppError::NotFound(format!(
                "card #{id} not found on board '{}' (#{})",
                clean(&full.board.name, 80),
                full.board.id
            )));
        }
    }
    let matches: Vec<CardLocation> = full
        .columns
        .iter()
        .flat_map(|entry| {
            entry
                .cards
                .iter()
                .filter(|card| card.card.note.as_deref() == Some(selector))
                .map(|card| CardLocation {
                    column: entry.column.clone(),
                    card: card.clone(),
                })
        })
        .collect();
    match matches.len() {
        0 => Err(AppError::NotFound(format!(
            "no card '{}' on board '{}' (#{}); pass the numeric card id from `ifg board card list`",
            clean(selector, 80),
            clean(&full.board.name, 80),
            full.board.id
        ))),
        1 => Ok(matches.into_iter().next().expect("length checked")),
        _ => {
            let candidates: Vec<String> = matches
                .iter()
                .map(|location| {
                    format!(
                        "#{} (column '{}' #{})",
                        location.card.card.id,
                        clean(&location.column.name, 60),
                        location.column.id
                    )
                })
                .collect();
            Err(AppError::Usage(format!(
                "card note '{}' is ambiguous on board '{}' (#{}): candidates {}; pass the numeric id",
                clean(selector, 80),
                clean(&full.board.name, 80),
                full.board.id,
                candidates.join(", ")
            )))
        }
    }
}

fn resolve_card_in_column(entry: &BoardColumnFull, selector: &str) -> Result<BoardCard, AppError> {
    if let Ok(id) = selector.parse::<i64>() {
        if id > 0 {
            if let Some(card) = entry.cards.iter().find(|card| card.card.id == id) {
                return Ok(card.card.clone());
            }
            return Err(AppError::NotFound(format!(
                "card #{id} not found in column '{}' (#{})",
                clean(&entry.column.name, 80),
                entry.column.id
            )));
        }
    }
    let matches: Vec<&BoardCardFull> = entry
        .cards
        .iter()
        .filter(|card| card.card.note.as_deref() == Some(selector))
        .collect();
    match matches.as_slice() {
        [card] => Ok(card.card.clone()),
        [] => Err(AppError::NotFound(format!(
            "no card '{}' in column '{}' (#{})",
            clean(selector, 80),
            clean(&entry.column.name, 80),
            entry.column.id
        ))),
        many => {
            let candidates: Vec<String> = many
                .iter()
                .map(|card| format!("#{}", card.card.id))
                .collect();
            Err(AppError::Usage(format!(
                "card note '{}' is ambiguous in column '{}' (#{}): candidates {}; pass the numeric id",
                clean(selector, 80),
                clean(&entry.column.name, 80),
                entry.column.id,
                candidates.join(", ")
            )))
        }
    }
}

async fn resolve_issue_id(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    number: i64,
) -> Result<i64, AppError> {
    let value = ctx
        .client
        .issues(&repo.owner, &repo.name)
        .get_raw(number)
        .await?;
    value
        .get("id")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
        .ok_or_else(|| {
            AppError::Other(format!(
                "issue #{number} response did not include its database id"
            ))
        })
}

fn print_board(repo: &RepoContext, full: &BoardFull) {
    let board = &full.board;
    output::line!("#{} {}  ({repo})", board.id, clean(&board.name, 120));
    if let Some(description) = &board.description {
        if !description.trim().is_empty() {
            output::line!("  {}", clean_one_line(description, 240));
        }
    }
    output::line!(
        "  {} column(s), {} card(s)",
        full.columns.len(),
        full.columns
            .iter()
            .map(|entry| entry.cards.len())
            .sum::<usize>()
    );
    for entry in &full.columns {
        output::line!();
        let color = entry
            .column
            .color
            .as_deref()
            .map(|color| format!(" {}", clean_one_line(color, 20)))
            .unwrap_or_default();
        output::line!(
            "COLUMN #{} pos {} {}{} — {} card(s)",
            entry.column.id,
            entry.column.position,
            clean(&entry.column.name, 80),
            color,
            entry.cards.len()
        );
        if entry.cards.is_empty() {
            output::line!("  (no cards)");
            continue;
        }
        for card in &entry.cards {
            let issue = match &card.issue {
                Some(issue) => format!(
                    " issue #{} {}",
                    issue.number,
                    clean_one_line(&issue.title, 120)
                ),
                None => String::new(),
            };
            output::line!(
                "  CARD #{} pos {}{}",
                card.card.id,
                card.card.position,
                issue
            );
            if let Some(note) = &card.card.note {
                if !note.is_empty() {
                    output::line!("    note: {}", clean_one_line(note, 200));
                }
            }
        }
    }
}

fn card_summary(column: &BoardColumn, card: &BoardCardFull) -> String {
    let mut summary = format!(
        "card #{} in column '{}' (#{}) at position {}",
        card.card.id,
        clean(&column.name, 60),
        column.id,
        card.card.position
    );
    if let Some(issue) = &card.issue {
        summary.push_str(&format!(
            ", issue #{} '{}'",
            issue.number,
            clean_one_line(&issue.title, 60)
        ));
    } else if let Some(issue_id) = card.card.issue_id {
        summary.push_str(&format!(", issue id {issue_id}"));
    }
    if let Some(note) = &card.card.note {
        if !note.is_empty() {
            summary.push_str(&format!(", note '{}'", clean_one_line(note, 60)));
        }
    }
    summary
}

fn warn_impact(message: &str) {
    eprintln!("warning: {message}");
}

fn parse<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, AppError> {
    serde_json::from_value(value)
        .map_err(|error| AppError::Other(format!("unexpected board response: {error}")))
}

fn clean(text: &str, max_chars: usize) -> String {
    clean_one_line(text, max_chars)
}

fn clean_option(text: Option<&str>, max_chars: usize) -> String {
    text.map(|text| clean_one_line(text, max_chars))
        .unwrap_or_default()
}

/// Sanitize server text, fold whitespace into single spaces and truncate to
/// `max_chars` characters (Unicode scalar values, not bytes).
fn clean_one_line(text: &str, max_chars: usize) -> String {
    let sanitized = output::sanitize(text);
    let collapsed = sanitized.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let mut out: String = collapsed
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_one_line_folds_and_truncates_by_characters() {
        assert_eq!(clean_one_line("a\n b\tc", 20), "a b c");
        assert_eq!(clean_one_line("中文标题很长", 5), "中文标题…");
        assert_eq!(clean_one_line("ab\u{1b}[31mcd", 20), "ab[31mcd");
    }
}

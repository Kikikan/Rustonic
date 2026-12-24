use std::collections::BTreeSet;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::auth::now;
use crate::config::NamedGroups;
use crate::db::scim::{self as db, Provision};
use crate::db::synced_groups;
use crate::time::date_time;

use super::{Error, Mutation};

const USER_SCHEMA: &str = "urn:ietf:params:scim:schemas:core:2.0:User";
const GROUP_SCHEMA: &str = "urn:ietf:params:scim:schemas:core:2.0:Group";
const MAX_PAGE: i64 = 100;

#[derive(Clone, Copy)]
pub enum Collection {
    Users,
    Groups,
}

impl Collection {
    pub fn parse(name: &str) -> Result<Self, Error> {
        match name {
            "Users" => Ok(Self::Users),
            "Groups" => Ok(Self::Groups),
            _ => Err(Error::missing()),
        }
    }

    fn prefix(self) -> &'static str {
        match self {
            Self::Users => "u-",
            Self::Groups => "g-",
        }
    }

    pub fn id(self, value: &str) -> Result<i64, Error> {
        value
            .strip_prefix(self.prefix())
            .filter(|value| value.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|&id| id > 0)
            .ok_or_else(Error::missing)
    }

    pub fn get(
        self,
        connection: &Connection,
        issuer: &str,
        base: &str,
        id: i64,
    ) -> rusqlite::Result<Option<Value>> {
        match self {
            Self::Users => db::user(connection, issuer, id)?
                .map(|row| user_json(base, row))
                .transpose(),
            Self::Groups => Ok(db::group(connection, issuer, id)?.map(|row| group_json(base, row))),
        }
    }

    pub fn list(
        self,
        connection: &Connection,
        issuer: &str,
        base: &str,
        page: &Page,
    ) -> rusqlite::Result<(i64, Vec<Value>)> {
        let offset = page.start - 1;
        match self {
            Self::Users => {
                let (total, rows) = db::users(connection, issuer, offset, page.count)?;
                let entries = rows
                    .into_iter()
                    .map(|row| user_json(base, row).map(|row| page.select(row)))
                    .collect::<rusqlite::Result<_>>()?;
                Ok((total, entries))
            }
            Self::Groups => {
                let (total, rows) = db::groups(connection, issuer, offset, page.count)?;
                Ok((
                    total,
                    rows.into_iter()
                        .map(|row| page.select(group_json(base, row)))
                        .collect(),
                ))
            }
        }
    }
}

pub struct Page {
    pub start: i64,
    count: i64,
    selection: Selection,
}

enum Selection {
    All,
    Include(Vec<String>),
    Exclude(Vec<String>),
}

impl Page {
    pub fn parse(query: Option<&str>) -> Result<Self, Error> {
        let mut page = Self {
            start: 1,
            count: MAX_PAGE,
            selection: Selection::All,
        };
        for (name, value) in form_urlencoded::parse(query.unwrap_or_default().as_bytes()) {
            let number = || {
                value.parse::<i64>().map_err(|_| {
                    Error::invalid("invalidValue", "Paging parameters must be integers.")
                })
            };
            match name.as_ref() {
                "startIndex" => page.start = number()?.max(1),
                "count" => page.count = number()?.clamp(0, MAX_PAGE),
                "filter" => {
                    return Err(Error::invalid(
                        "invalidFilter",
                        "SCIM filtering is not supported.",
                    ));
                }
                "sortBy" | "sortOrder" => {
                    return Err(Error::invalid(
                        "invalidValue",
                        "SCIM sorting is not supported.",
                    ));
                }
                "attributes" | "excludedAttributes" => {
                    if !matches!(page.selection, Selection::All) {
                        return Err(Error::invalid(
                            "invalidValue",
                            "Use either attributes or excludedAttributes once.",
                        ));
                    }
                    let paths = value
                        .split(',')
                        .map(|value| value.trim().to_ascii_lowercase())
                        .collect();
                    page.selection = if name == "attributes" {
                        Selection::Include(paths)
                    } else {
                        Selection::Exclude(paths)
                    };
                }
                _ => {}
            }
        }
        Ok(page)
    }

    pub fn select(&self, mut value: Value) -> Value {
        match &self.selection {
            Selection::All => {}
            Selection::Include(paths) => {
                project(&mut value, "", |path| {
                    paths.iter().any(|wanted| {
                        path == wanted
                            || path
                                .strip_prefix(wanted)
                                .is_some_and(|tail| tail.starts_with('.'))
                            || wanted
                                .strip_prefix(path)
                                .is_some_and(|tail| tail.starts_with('.'))
                    })
                });
            }
            Selection::Exclude(paths) => project(&mut value, "", |path| {
                !paths.iter().any(|excluded| path == excluded)
            }),
        }
        value
    }
}

fn project(value: &mut Value, prefix: &str, keep: impl Fn(&str) -> bool + Copy) {
    match value {
        Value::Object(object) => object.retain(|name, value| {
            if prefix.is_empty() && matches!(name.as_str(), "id" | "schemas") {
                return true;
            }
            let path = format!("{prefix}{}", name.to_ascii_lowercase());
            if !keep(&path) {
                return false;
            }
            project(value, &format!("{path}."), keep);
            true
        }),
        Value::Array(values) => values
            .iter_mut()
            .for_each(|value| project(value, prefix, keep)),
        _ => {}
    }
}

fn user_json(base: &str, user: db::User) -> rusqlite::Result<Value> {
    let attributes = serde_json::from_str(&user.attributes).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(error))
    })?;
    let mut resource = Value::Object(attributes);
    let id = format!("u-{}", user.id);
    resource["schemas"] = json!([USER_SCHEMA]);
    resource["id"] = json!(id);
    resource["externalId"] = json!(user.external_id);
    resource["userName"] = json!(user.user_name);
    resource["displayName"] = json!(user.display_name);
    resource["active"] = json!(user.active);
    resource["meta"] = json!({
        "resourceType": "User", "created": date_time(user.created), "lastModified": date_time(user.changed),
        "location": format!("{base}/Users/{id}"),
    });
    Ok(resource)
}

fn group_json(base: &str, group: db::Group) -> Value {
    let id = format!("g-{}", group.id);
    let members: Vec<_> = group
        .members
        .into_iter()
        .map(|id| {
            json!({
                "value": format!("u-{id}"), "$ref": format!("{base}/Users/u-{id}"), "type": "User",
            })
        })
        .collect();
    let mut resource = json!({
        "schemas": [GROUP_SCHEMA], "id": id, "displayName": group.display_name, "members": members,
        "meta": {"resourceType": "Group", "created": date_time(group.created),
            "lastModified": date_time(group.changed), "location": format!("{base}/Groups/{id}")}
    });
    if let Some(external) = group.external_id {
        resource["externalId"] = json!(external);
    }
    resource
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInput {
    external_id: Option<String>,
    user_name: String,
    display_name: Option<String>,
    active: Option<bool>,
    #[serde(flatten)]
    profile: ProfileAttributes,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProfileAttributes {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<Name>,
    #[serde(skip_serializing_if = "Option::is_none")]
    emails: Option<Vec<Email>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    nick_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    locale: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timezone: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Name {
    #[serde(skip_serializing_if = "Option::is_none")]
    formatted: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    given_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    family_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    middle_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    honorific_prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    honorific_suffix: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Email {
    value: String,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    primary: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupInput {
    external_id: Option<String>,
    display_name: String,
    members: Option<Vec<Member>>,
}

#[derive(Deserialize)]
struct Member {
    value: String,
    #[serde(rename = "type")]
    kind: Option<String>,
}

pub enum Input {
    User(Box<UserInput>),
    Group(GroupInput),
}

impl Input {
    pub fn parse(collection: Collection, body: Value) -> Result<Self, Error> {
        let expected = match collection {
            Collection::Users => USER_SCHEMA,
            Collection::Groups => GROUP_SCHEMA,
        };
        if let Some(schemas) = body.get("schemas")
            && !schemas
                .as_array()
                .is_some_and(|values| values.iter().any(|value| value == expected))
        {
            return Err(Error::invalid(
                "invalidValue",
                "The SCIM schema does not match the endpoint.",
            ));
        }
        match collection {
            Collection::Users => serde_json::from_value(body).map(Self::User),
            Collection::Groups => serde_json::from_value(body).map(Self::Group),
        }
        .map_err(|_| {
            Error::invalid(
                "invalidValue",
                "The SCIM resource has missing or invalid fields.",
            )
        })
    }

    pub fn save(
        self,
        connection: &Connection,
        issuer: &str,
        base: &str,
        named: &NamedGroups,
        id: Option<i64>,
    ) -> Mutation<Value> {
        match self {
            Self::User(input) => save_user(connection, issuer, base, id, *input),
            Self::Group(input) => save_group(connection, issuer, base, named, id, input),
        }
    }
}

fn save_user(
    connection: &Connection,
    issuer: &str,
    base: &str,
    id: Option<i64>,
    input: UserInput,
) -> Mutation<Value> {
    if input.user_name.trim().is_empty() {
        return Ok(Err(Error::invalid("invalidValue", "userName is required.")));
    }
    let current = if let Some(id) = id {
        let Some(user) = db::user(connection, issuer, id)? else {
            return Ok(Err(Error::missing()));
        };
        Some(user)
    } else {
        None
    };
    let subject = input
        .external_id
        .as_deref()
        .or_else(|| current.as_ref().map(|user| user.external_id.as_str()));
    let Some(subject) = subject.filter(|value| !value.trim().is_empty()) else {
        return Ok(Err(Error::invalid(
            "invalidValue",
            "externalId must match the OpenID Connect subject.",
        )));
    };
    let existing = db::provision(connection, issuer, subject)?;
    if let Some(user) = &current
        && user.external_id != subject
    {
        return Ok(Err(match existing {
            Provision::New => Error::invalid("mutability", "A user's externalId cannot change."),
            _ => Error::conflict("A user already has this externalId."),
        }));
    }
    if db::user_name_taken(connection, issuer, subject, &input.user_name)? {
        return Ok(Err(Error::conflict("A user already has this userName.")));
    }
    let now = now();
    let id = if let Some(id) = id {
        id
    } else {
        match existing {
            Provision::New => db::create_user(connection, issuer, subject, &input.user_name, now)?,
            Provision::Link(id) => id,
            Provision::Duplicate => {
                return Ok(Err(Error::conflict("A user already has this externalId.")));
            }
        }
    };
    let display = input
        .display_name
        .as_deref()
        .or_else(|| input.profile.name.as_ref()?.formatted.as_deref())
        .unwrap_or(&input.user_name);
    let attributes = serde_json::to_string(&input.profile)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    let active = input
        .active
        .unwrap_or_else(|| current.as_ref().is_none_or(|user| user.active));
    db::save_user(
        connection,
        id,
        &db::Profile {
            user_name: &input.user_name,
            display_name: display,
            attributes: &attributes,
            active,
            changed: now,
        },
    )?;
    let user = db::user(connection, issuer, id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    Ok(Ok(user_json(base, user)?))
}

fn save_group(
    connection: &Connection,
    issuer: &str,
    base: &str,
    named: &NamedGroups,
    id: Option<i64>,
    input: GroupInput,
) -> Mutation<Value> {
    if input.display_name.trim().is_empty()
        || input
            .external_id
            .as_ref()
            .is_some_and(|id| id.trim().is_empty())
    {
        return Ok(Err(Error::invalid(
            "invalidValue",
            "The group name and any externalId must be nonempty.",
        )));
    }
    let now = now();
    let current = if let Some(id) = id {
        let Some(group) = db::group(connection, issuer, id)? else {
            return Ok(Err(Error::missing()));
        };
        Some(group)
    } else {
        None
    };
    let external_id = input
        .external_id
        .or_else(|| current.as_ref().and_then(|group| group.external_id.clone()));
    if let Some(external) = &external_id
        && let Some(other) = db::group_by_external(connection, issuer, external)?
        && Some(other) != id
    {
        return Ok(Err(Error::conflict("A group already has this externalId.")));
    }
    let mut members = BTreeSet::new();
    for member in input.members.unwrap_or_default() {
        let Ok(member_id) = Collection::Users.id(&member.value) else {
            return Ok(Err(Error::invalid(
                "invalidValue",
                "Group members must be SCIM user IDs.",
            )));
        };
        if member
            .kind
            .is_some_and(|kind| !kind.eq_ignore_ascii_case("User"))
            || db::user(connection, issuer, member_id)?.is_none()
        {
            return Ok(Err(Error::invalid(
                "invalidValue",
                "The group member is not a user of this provider.",
            )));
        }
        members.insert(member_id);
    }
    let group = db::save_group(
        connection,
        issuer,
        id,
        &db::Group {
            id: id.unwrap_or_default(),
            external_id,
            display_name: input.display_name,
            created: current.as_ref().map_or(now, |group| group.created),
            changed: now,
            members: members.into_iter().collect(),
        },
    )?;
    let former = current.as_ref().map_or(&[][..], |group| &group.members);
    if let Some(old) = &current
        && old.display_name != group.display_name
    {
        synced_groups::apply(connection, issuer, named, &old.display_name, former, now)?;
    }
    synced_groups::apply(connection, issuer, named, &group.display_name, former, now)?;
    Ok(Ok(group_json(base, group)))
}

#[cfg(test)]
mod tests {
    use super::Collection;

    #[test]
    fn resource_ids_require_a_positive_number_and_the_correct_type() {
        assert_eq!(Collection::Users.id("u-42").ok(), Some(42));
        assert_eq!(Collection::Groups.id("g-27").ok(), Some(27));
        for id in [
            "u-0",
            "u--1",
            "u-+1",
            "u-",
            "g-42",
            "u-999999999999999999999",
        ] {
            assert!(Collection::Users.id(id).is_err(), "{id}");
        }
    }
}

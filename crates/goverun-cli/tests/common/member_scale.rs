//! Functional parity with the 200-account SQLAlchemy qualification.
use super::{Team, apps::client, new_identity};
use crate::tasks::Web;
use reqwest::{Method, blocking::Client};
use serde_json::{Value, json};
use std::{collections::HashMap, fs, thread};

#[path = "member_load.rs"]
mod load;
#[path = "orm/mod.rs"]
mod orm;

struct Directory<'a> {
    team: &'a Team,
    client: Client,
    admin: String,
}

struct Employee {
    email: String,
    role: &'static str,
    web: Option<Web>,
}

impl<'a> Directory<'a> {
    fn new(team: &'a Team) -> Self {
        Self {
            team,
            client: client(),
            admin: fs::read_to_string(&team.session).unwrap(),
        }
    }

    fn provision<T: Send>(&self, create: impl Fn(usize) -> T + Sync) -> Vec<T> {
        // Keep an Argon2 slot free for interactive users.
        thread::scope(|s| {
            let create = &create;
            let workers: Vec<_> = (0..3)
                .map(|start| {
                    s.spawn(move || (start..200).step_by(3).map(create).collect::<Vec<_>>())
                })
                .collect();
            workers
                .into_iter()
                .flat_map(|w| w.join().unwrap())
                .collect()
        })
    }

    fn identities(&self) -> HashMap<String, String> {
        let directory = self.request("accounts", None, Some(&self.admin), 200);
        directory["users"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|u| u["mfa"] == true)
            .map(|u| {
                (
                    u["email"].as_str().unwrap().to_owned(),
                    u["id"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    fn request(
        &self,
        path: &str,
        data: Option<Value>,
        token: Option<&str>,
        expected: u16,
    ) -> Value {
        let url = format!("http://127.0.0.1:{}/api/v1/{path}", self.team.t.port);
        let mut req = match data {
            Some(data) => self.client.post(url).json(&data),
            None => self.client.get(url),
        };
        if let Some(token) = token {
            req = req.bearer_auth(token);
        }
        let response = req.send().unwrap();
        assert_eq!(response.status(), expected, "{path}");
        if expected == 200 {
            response.json().unwrap()
        } else {
            Value::Null
        }
    }

    fn activate(&self, email: &str) -> String {
        let invite = self.request(
            "accounts/invite",
            Some(json!({"email":email})),
            Some(&self.admin),
            200,
        );
        let mut data = new_identity(email);
        data["token"] = invite["invitation"].clone();
        let reply = self.request("auth/native/activate", Some(data), None, 200);
        reply["accessToken"].as_str().unwrap().to_owned()
    }
    fn register(&self, index: usize) -> Employee {
        let email = format!("employee{index}@example.test");
        let role = ["editor", "viewer", "editor", "none"][index % 4];
        let credential = self.activate(&email);
        let token = credential.as_str();
        let web = if role == "none" {
            self.request("apps/probe/web-session", Some(json!({})), Some(token), 403);
            None
        } else {
            self.request(
                "console/apps/probe/grants",
                Some(json!({"email":email,"role":role})),
                Some(&self.admin),
                200,
            );
            let session = self.request("apps/probe/web-session", Some(json!({})), Some(token), 200);
            Some(Web::exchange(
                &self.team.t,
                self.client.clone(),
                "probe",
                session["url"].as_str().unwrap(),
                false,
            ))
        };
        Employee { email, role, web }
    }
}

pub(super) fn check(team: &Team) {
    let dir = Directory::new(team);
    let people = dir.provision(|i| dir.register(i));
    let ids = dir.identities();
    assert_eq!(people.len(), 200);
    assert!(people.iter().all(|p| ids.contains_key(p.email.as_str())));
    assert_eq!(people.iter().filter(|p| p.web.is_some()).count(), 150);
    for method in [Method::POST, Method::GET] {
        thread::scope(|s| {
            for person in &people {
                let Some(web) = &person.web else { continue };
                let id = &ids[person.email.as_str()];
                let method = method.clone();
                s.spawn(move || {
                    let response = web.visit(method.clone(), "/tasks");
                    if person.role == "viewer" && method == Method::POST {
                        assert_eq!(response.status(), 403);
                    } else {
                        assert_eq!(response.status(), 200);
                        let data: Value = response.json().unwrap();
                        let expected = if person.role == "editor" {
                            json!([id])
                        } else {
                            json!([])
                        };
                        assert_eq!(data["owners"], expected);
                    }
                });
            }
        });
    }
}

use super::{MEMBER, Team, last, new_identity, next_code};
use serde_json::{Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

impl Team {
    pub(super) fn recover(&self) -> Value {
        let lost = ["recover", "--stdin", "--lost-authenticator"];
        let mut reset = new_identity(MEMBER);
        reset["recovery"] = self.recovery.clone();
        reset["currentPassword"] = self.account["password"].clone();
        let receipt = last(&self.member(&lost, Some(reset.clone()), 0));
        assert!(receipt["recovery"].is_string() && receipt["recovery"] != self.recovery);
        let mut reused = new_identity(MEMBER);
        reused["recovery"] = self.recovery.clone();
        reused["currentPassword"] = reset["password"].clone();
        self.member(&lost, Some(reused), 1);
        self.member(&["logout"], None, 0);
        self.member(&["whoami"], None, 1);
        let login = json!({"email":MEMBER,"password":reset["password"],"code":next_code(&reset)});
        self.member(&["login", "--stdin"], Some(login), 0);
        // Wait for a fresh time step before the second recovery path.
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        std::thread::sleep(Duration::from_secs(31 - now.as_secs() % 30));
        let mut identity = new_identity(MEMBER);
        identity["recovery"] = receipt["recovery"].clone();
        identity["currentCode"] = next_code(&reset).into();
        let changed = last(&self.member(&["recover", "--stdin"], Some(identity.clone()), 0));
        assert!(changed["recovery"].is_string() && changed["recovery"] != identity["recovery"]);
        self.audit();
        identity
    }

    fn audit(&self) {
        let log = self.t.success(&["users", "audit", "--json"], None);
        let entries: Vec<Value> = serde_json::from_str(&log).unwrap();
        for action in [
            "invite", "activate", "disable", "recover", "access", "logout",
        ] {
            assert!(
                entries.iter().any(|e| e["action"] == action
                    && e["account"] == MEMBER
                    && e["allowed"] == true),
                "Missing {action} event"
            );
        }
        assert!(entries.iter().any(|e| e["action"] == "login"
            && e["account"] == MEMBER
            && e["allowed"] == false
            && e["actor"].is_null()));
        for value in [
            &self.recovery,
            &self.account["password"],
            &self.account["seed"],
            &self.account["token"],
        ] {
            assert!(!log.contains(value.as_str().unwrap()));
        }
    }

    pub(super) fn check_lockout(&self, identity: &Value) {
        // Only this test's newly enrolled employee. Verify Core's lockout
        // threshold with a fixed, deliberately malformed MFA input.
        let login = ["login", "--stdin"];
        let mut data = json!({"email":MEMBER,"password":identity["password"],"code":"00000x"});
        for _ in 0..5 {
            self.member(&login, Some(data.clone()), 1);
        }
        data["code"] = next_code(identity).into();
        self.member(&login, Some(data), 1);
        let activity = self.json(&["users", "audit", "--json"]);
        let failed =
            activity.as_array().unwrap().iter().filter(|e| {
                e["account"] == MEMBER && e["action"] == "login" && e["allowed"] == false
            });
        assert!(failed.count() >= 5);
    }
}

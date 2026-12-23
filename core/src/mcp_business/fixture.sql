-- Disposable development database only. Apply after Core has bootstrapped,
-- then restart Core to install its generated RLS and column grants. There are
-- deliberately no app-executor grants or handwritten policies in this fixture.
-- BEGIN synthetic accounts
INSERT INTO rootcx_system.users(id,email,display_name) VALUES
 ('10000000-0000-4000-8000-000000000001','lea@example.test','Léa'),
 ('10000000-0000-4000-8000-000000000002','paul@example.test','Paul'),
 ('10000000-0000-4000-8000-000000000003','sarah@example.test','Sarah');
-- END synthetic accounts

INSERT INTO rootcx_system.apps(id,name,manifest) VALUES ('mcp_expenses','Test Expenses',
 '{"appId":"mcp_expenses","name":"Test Expenses","dataContract":[
    {"entityName":"expense","fields":[
      {"name":"owner_id","type":"uuid","owner":true,"required":true},
      {"name":"amount","type":"decimal","precision":12,"scale":2,"required":true},
      {"name":"memo","type":"text"},
      {"name":"receipt","type":"text","sensitive":true}
    ]},
    {"entityName":"reimbursement","fields":[
      {"name":"owner_id","type":"uuid","owner":true,"required":true},
      {"name":"amount","type":"decimal","precision":12,"scale":2,"required":true}
    ]}
 ]}');
INSERT INTO rootcx_system.app_installations(app_id,generation) VALUES ('mcp_expenses',1);
CREATE SCHEMA mcp_expenses;
CREATE TABLE mcp_expenses.expense (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    owner_id uuid NOT NULL,
    amount numeric(12,2) NOT NULL CHECK (amount > 0),
    memo text,
    receipt text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE mcp_expenses.reimbursement (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    owner_id uuid NOT NULL,
    amount numeric(12,2) NOT NULL CHECK (amount > 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
INSERT INTO mcp_expenses.expense(owner_id,amount,memo,receipt) VALUES
 ('10000000-0000-4000-8000-000000000001',42.00,'private memo L','private receipt L'),
 ('10000000-0000-4000-8000-000000000002',15.50,'private memo P','private receipt P');
SELECT rootcx_system.enable_tracking('mcp_expenses.expense'::regclass);
SELECT rootcx_system.enable_tracking('mcp_expenses.reimbursement'::regclass);

INSERT INTO rootcx_system.rbac_roles(name,permissions) VALUES
 ('mcp_expenses_reader',ARRAY['mcp:connect:pilot','app:mcp_expenses:invoke','app:mcp_expenses:expense.read.own','app:mcp_expenses:mcp:expenses.read']),
 ('mcp_expenses_writer',ARRAY['app:mcp_expenses:expense.create.own','app:mcp_expenses:reimbursement.create.own','app:mcp_expenses:mcp:expenses.create','app:mcp_expenses:mcp:reimbursement.create']),
 ('mcp_expenses_reviewer',ARRAY['app:mcp_expenses:mcp:reimbursement.approve']);
INSERT INTO rootcx_system.rbac_assignments(user_id,role) VALUES
 ('10000000-0000-4000-8000-000000000001','mcp_expenses_reader'),
 ('10000000-0000-4000-8000-000000000001','mcp_expenses_writer'),
 ('10000000-0000-4000-8000-000000000002','mcp_expenses_reader'),
 ('10000000-0000-4000-8000-000000000003','mcp_expenses_reviewer');

CREATE TABLE rootcx_system.native_workload_routes (
    execution_login name PRIMARY KEY REFERENCES rootcx_system.native_executions(login),
    address inet UNIQUE NOT NULL
);
REVOKE ALL ON rootcx_system.native_workload_routes FROM PUBLIC;

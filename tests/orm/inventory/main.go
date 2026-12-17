// Integration workload. Only the migrate subcommand runs against development.
package main

import (
	"encoding/json"
	"errors"
	"gorm.io/driver/postgres"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
	"net/http"
	"net/url"
	"os"
	"strings"
)

type Item struct {
	ID        int64  `gorm:"primaryKey"`
	OwnerID   string `gorm:"type:text;not null;uniqueIndex:owner_reference"`
	Reference string `gorm:"size:96;not null;uniqueIndex:owner_reference"`
	Tenant    *string
	Status    *string
}

func (Item) TableName() string { return "inventory.items" }

var rollback = errors.New("rollback")

func main() {
	conn, err := url.Parse(os.Getenv("DATABASE_URL"))
	if err != nil {
		panic("invalid database URL")
	}
	params := conn.Query()
	params.Set("default_query_exec_mode", "exec")
	conn.RawQuery = params.Encode()
	db, err := gorm.Open(postgres.Open(conn.String()), &gorm.Config{
		DisableAutomaticPing: true, Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		panic(err)
	}
	pool, _ := db.DB()
	pool.SetMaxOpenConns(8)
	pool.SetMaxIdleConns(8)
	if len(os.Args) == 2 && os.Args[1] == "migrate" && os.Getenv("GOVERUN_APP") == "" {
		if err := db.AutoMigrate(&Item{}); err != nil {
			panic(err)
		}
		return
	}
	http.HandleFunc("/", func(w http.ResponseWriter, r *http.Request) {
		var input struct{ Op, Target string }
		if json.NewDecoder(r.Body).Decode(&input) != nil {
			w.WriteHeader(400)
			return
		}
		owner := r.Header.Get("X-Goverun-User")
		data := map[string]any{}
		err := db.WithContext(r.Context()).Transaction(func(tx *gorm.DB) error {
			var pid int
			if input.Op != "unbound" {
				if err := tx.Raw("SELECT pooled.bind(?)", r.Header.Get("X-Goverun-Ticket")).Scan(&pid).Error; err != nil {
					return err
				}
			}
			data["pid"] = pid
			owners := []string{}
			switch input.Op {
			case "secret":
				return tx.Model(&Item{}).Pluck("tenant", &owners).Error
			case "cross":
				out := tx.Model(&Item{}).Where("owner_id=?", input.Target).Update("status", "changed")
				data["changed"] = out.RowsAffected
				return out.Error
			case "wrong", "create", "rollback":
				item := Item{OwnerID: owner, Reference: "new-" + owner}
				if input.Target != "" {
					item.OwnerID = input.Target
				}
				if err := tx.Select("OwnerID", "Reference").Create(&item).Error; err != nil {
					return err
				}
				if input.Op == "rollback" {
					return rollback
				}
			}
			err := tx.Model(&Item{}).Pluck("owner_id", &owners).Error
			data["owners"] = owners
			return err
		})
		if err != nil {
			if errors.Is(err, rollback) {
				w.WriteHeader(409)
			} else if strings.Contains(err.Error(), "SQLSTATE 42501") {
				w.WriteHeader(403)
			} else {
				w.WriteHeader(500)
			}
			return
		}
		json.NewEncoder(w).Encode(data)
	})
	panic(http.ListenAndServe(":8080", nil))
}

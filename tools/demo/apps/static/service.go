// A single in-memory seed and a per-guest counter. The listener is idle at
// capture. Each response closes its connection and uses fresh kernel bytes.
package main

import (
	"bufio"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"os"
	"strconv"
	"strings"
	"sync/atomic"
	"time"
)

func nonce() string {
	f, err := os.Open("/dev/urandom")
	if err != nil {
		panic(err)
	}
	defer f.Close()
	var b [16]byte
	if _, err := io.ReadFull(f, b[:]); err != nil {
		panic(err)
	}
	return hex.EncodeToString(b[:])
}

func main() {
	data, err := os.ReadFile(os.Args[1])
	if err != nil {
		panic(err)
	}
	seed := nonce()
	var count atomic.Uint64
	addr := "169.254.0.2:8080"
	stdio := len(os.Args) == 3 && os.Args[2] == "--stdio"
	if stdio {
		addr = "127.0.0.1:0"
	}
	listener, err := net.Listen("tcp4", addr)
	if err != nil {
		panic(err)
	}
	serve := func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Connection", "close")
		w.Header().Set("Content-Type", "application/json")
		row := map[string]any{"seed": seed, "fixture": strings.TrimSpace(string(data)), "nonce": nonce()}
		if strings.HasPrefix(r.URL.Path, "/quote/") {
			units, err := strconv.Atoi(strings.TrimPrefix(r.URL.Path, "/quote/"))
			if err != nil || units < 1 || units > 50 {
				http.Error(w, "invalid quantity", http.StatusBadRequest)
				return
			}
			// Synthetic volume pricing in integer cents.
			price := 125
			if units >= 25 {
				price = 110
			}
			row["units"], row["total"] = units, units*price
			count.Add(1)
		} else if r.URL.Path == "/work" {
			count.Add(1)
		} else if r.URL.Path != "/" {
			http.NotFound(w, r)
			return
		}
		row["count"] = count.Load()
		json.NewEncoder(w).Encode(row)
	}
	server := &http.Server{Handler: http.HandlerFunc(serve), ReadHeaderTimeout: 3 * time.Second}
	server.SetKeepAlivesEnabled(false)
	if !stdio {
		log.Fatal(server.Serve(listener))
	}
	// Only the opt-in process/container comparison uses this local client.
	go func() { log.Fatal(server.Serve(listener)) }()
	client := http.Client{Timeout: 3 * time.Second, Transport: &http.Transport{DisableKeepAlives: true}}
	input := bufio.NewScanner(os.Stdin)
	for input.Scan() {
		path := input.Text()
		if path == "/memory" {
			data, err := os.ReadFile("/proc/self/smaps_rollup")
			if err != nil {
				panic(err)
			}
			if err := json.NewEncoder(os.Stdout).Encode(string(data)); err != nil {
				panic(err)
			}
			continue
		}
		if path == "/reset" {
			count.Store(0)
			path = "/"
		}
		if path != "/" && path != "/work" && !strings.HasPrefix(path, "/quote/") {
			panic("unknown request")
		}
		res, err := client.Get("http://" + listener.Addr().String() + path)
		if err != nil {
			panic(err)
		}
		body, err := io.ReadAll(res.Body)
		res.Body.Close()
		if err != nil || res.StatusCode != 200 {
			panic("probe failed")
		}
		fmt.Print(string(body))
	}
}

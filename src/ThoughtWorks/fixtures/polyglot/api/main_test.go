package main

import "testing"

func TestGreeting(t *testing.T) {
	if got := greeting(""); got != "Hello, world!" {
		t.Fatalf("got %q", got)
	}
	if got := greeting("ThoughtWorks"); got != "Hello, ThoughtWorks!" {
		t.Fatalf("got %q", got)
	}
}

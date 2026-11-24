package main

import "fmt"

func main() {
	for {
		var url string
		fmt.Print("url> ")
		fmt.Scanln(&url)
		bodies := http1_1(url)
		fmt.Println(bodies)
	}
}

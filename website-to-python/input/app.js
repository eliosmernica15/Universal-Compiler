const totalElement = document.querySelector("#total");
const greetingElement = document.querySelector("#greeting");
const button = document.querySelector("#add-item");

let total = 0;
greetingElement.textContent = "Hello from the test shop";

button.addEventListener("click", () => {
  total = total + 1;
  totalElement.textContent = String(total);
});

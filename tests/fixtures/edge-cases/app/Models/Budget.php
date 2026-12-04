<?php

namespace App\Models;

use Illuminate\Database\Eloquent\Model;

class Budget extends Model
{
    protected $guarded = [];

    public function accounts()
    {
        return $this->hasMany(Account::class);
    }

    public function categories()
    {
        return $this->hasMany(Category::class);
    }

    public function currencies()
    {
        return $this->hasMany(Currency::class);
    }

    public function invoices()
    {
        return $this->hasMany(Invoice::class);
    }

    public function payees()
    {
        return $this->hasMany(Payee::class);
    }

    public function projects()
    {
        return $this->hasMany(Project::class);
    }

    public function tags()
    {
        return $this->hasMany(Tag::class);
    }
}
